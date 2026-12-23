import pytest

from ..nostr.event import make_event
from .helpers import (
    assert_reason_prefix,
    authenticate_if_challenged,
    ids,
    ids_still_returned,
    open_relay,
    publish_accepted,
    query_once,
    recent_past_timestamp,
)

REPLACEABLE = [0, 3, 10000, 19999]
ADDRESSABLE = [30000, 39999]
EPHEMERAL = [20000, 29999]
REGULAR = [1, 2, 4, 44, 1000, 9999]
PRIVATE = [4]


def _tags(kind):
    return [["d", "slot"]] if kind in ADDRESSABLE else []


def _version(key, kind, offset):
    return make_event(
        key,
        kind=kind,
        tags=_tags(kind),
        content=f"v{offset}",
        created_at=recent_past_timestamp() + offset,
    )


@pytest.mark.nip("01", level="DEFINITION")
@pytest.mark.parametrize("kind", REGULAR)
async def test_regular_events_are_all_stored(relay_url, service_url, key, kind):
    first = make_event(key, kind=kind, content="1", created_at=recent_past_timestamp())
    second = make_event(key, kind=kind, content="2", created_at=recent_past_timestamp() + 1)
    async with await open_relay(relay_url) as client:
        if kind in PRIVATE:
            await authenticate_if_challenged(client, service_url, key)
        await publish_accepted(client, first, second)
        got = await query_once(client, {"authors": [key.pubkey], "kinds": [kind]})
    assert set(ids(got)) == {first["id"], second["id"]}


async def _versions_after_publishing(client, key, kind, newer_first):
    old = _version(key, kind, 0)
    new = _version(key, kind, 10)
    first, second = (new, old) if newer_first else (old, new)
    await publish_accepted(client, first)
    await client.publish(second)
    return new, await query_once(client, {"authors": [key.pubkey], "kinds": [kind]})


@pytest.mark.nip("01", level="MUST")
@pytest.mark.parametrize("kind", REPLACEABLE + ADDRESSABLE)
async def test_newer_version_is_stored(relay_url, key, kind):
    async with await open_relay(relay_url) as client:
        new, got = await _versions_after_publishing(client, key, kind, newer_first=False)
    assert new in got


@pytest.mark.nip("01", level="MUST")
@pytest.mark.parametrize("kind", [0, 10000, 30000])
async def test_older_version_does_not_displace_newer(relay_url, key, kind):
    async with await open_relay(relay_url) as client:
        new, got = await _versions_after_publishing(client, key, kind, newer_first=True)
    assert new in got


@pytest.mark.nip("01", level="SHOULD")
@pytest.mark.parametrize("newer_first", [False, True], ids=["newer-last", "newer-first"])
@pytest.mark.parametrize("kind", REPLACEABLE + ADDRESSABLE)
async def test_only_newest_version_is_returned(relay_url, key, kind, newer_first):
    async with await open_relay(relay_url) as client:
        new, got = await _versions_after_publishing(client, key, kind, newer_first)
    assert got == [new]


@pytest.mark.nip("01", level="SHOULD")
@pytest.mark.parametrize("reverse", [False, True], ids=["low-id-last", "low-id-first"])
@pytest.mark.parametrize(
    "kind", [0, 10000, pytest.param(30000, marks=pytest.mark.unspecified, id="30000")]
)
async def test_same_timestamp_keeps_lowest_id(relay_url, key, kind, reverse):
    versions = [
        make_event(
            key, kind=kind, tags=_tags(kind), content=text, created_at=recent_past_timestamp()
        )
        for text in ("a", "b")
    ]
    lowest = min(versions, key=lambda e: e["id"])
    arrival = sorted(versions, key=lambda e: e["id"], reverse=not reverse)
    async with await open_relay(relay_url) as client:
        for event in arrival:
            await client.publish(event)
        assert await query_once(client, {"authors": [key.pubkey], "kinds": [kind]}) == [lowest]


@pytest.mark.nip("01", level="MUST")
async def test_replaceable_is_per_pubkey_and_kind(relay_url, key, other_key):
    events = [
        make_event(k, kind=kind, created_at=recent_past_timestamp() + i)
        for i, (k, kind) in enumerate([(key, 10001), (key, 10002), (other_key, 10001)])
    ]
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, *events)
        got = await query_once(client, {"authors": [key.pubkey, other_key.pubkey]})
    assert set(ids(got)) == set(ids(events))


@pytest.mark.nip("01", level="MUST")
async def test_addressable_is_per_d_value(relay_url, key):

    def version(identifier, offset, kind=30023):
        return make_event(
            key,
            kind=kind,
            tags=[["d", identifier]],
            content=str(offset),
            created_at=recent_past_timestamp() + offset,
        )

    first_a, second_a = version("a", 0), version("a", 1)
    b, upper_a, other_kind = version("b", 2), version("A", 3), version("a", 4, kind=30024)
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, first_a, second_a, b, upper_a, other_kind)
        got = await query_once(client, {"authors": [key.pubkey]})
    assert set(ids(got)) >= set(ids([second_a, b, upper_a, other_kind]))


@pytest.mark.nip("01")
@pytest.mark.unspecified
async def test_missing_d_tag_is_empty_value(relay_url, key):
    without = make_event(key, kind=30000, content="1", created_at=recent_past_timestamp())
    empty = make_event(
        key, kind=30000, tags=[["d", ""]], content="2", created_at=recent_past_timestamp() + 1
    )
    bare = make_event(
        key, kind=30000, tags=[["d"]], content="3", created_at=recent_past_timestamp() + 2
    )
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, without, empty)
        assert await query_once(client, {"authors": [key.pubkey]}) == [empty]
        await publish_accepted(client, bare)
        assert await query_once(client, {"authors": [key.pubkey]}) == [bare]


@pytest.mark.nip("01")
@pytest.mark.unspecified
async def test_only_first_d_tag_counts(relay_url, key):
    first = make_event(
        key, kind=30000, tags=[["d", "x"], ["d", "y"]], created_at=recent_past_timestamp()
    )
    second = make_event(key, kind=30000, tags=[["d", "x"]], created_at=recent_past_timestamp() + 1)
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, first, second)
        assert await query_once(client, {"authors": [key.pubkey]}) == [second]


@pytest.mark.nip("01")
@pytest.mark.unspecified
@pytest.mark.parametrize("kind", [0, 30000])
async def test_old_version_is_not_returned_by_id(relay_url, key, kind):
    old = _version(key, kind, 0)
    new = _version(key, kind, 10)
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, old, new)
        assert await ids_still_returned(client, old, new) == {new["id"]}


@pytest.mark.nip("01", level="SHOULD")
@pytest.mark.parametrize("kind", EPHEMERAL)
async def test_ephemeral_is_delivered_but_not_stored(relay_url, key, kind):
    event = make_event(key, kind=kind)
    async with await open_relay(relay_url) as client:
        assert await client.req("live", {"authors": [key.pubkey]}) == []
        await publish_accepted(client, event)
        assert await client.next_event("live") == event
        assert await query_once(client, {"ids": [event["id"]]}) == []
        assert await query_once(client, {"authors": [key.pubkey], "kinds": [kind]}) == []


@pytest.mark.nip("01", level="MUST")
async def test_ephemeral_without_listener_gets_ok(relay_url, key):
    async with await open_relay(relay_url) as client:
        ok = await client.publish(make_event(key, kind=20001))
    if not ok.accepted:
        assert_reason_prefix(ok, "mute")
