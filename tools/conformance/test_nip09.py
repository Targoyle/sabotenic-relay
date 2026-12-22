import pytest

from ..nostr.event import make_event
from .helpers import (
    assert_reason_prefix,
    ids,
    ids_still_returned,
    open_relay,
    publish_accepted,
    query_once,
    recent_past_timestamp,
    unique_text,
)


def _note(key, offset=0):
    return make_event(key, content=unique_text(), created_at=recent_past_timestamp() + offset)


def _deletion(key, *events, tags=(), offset=100):
    targets = [["e", event["id"]] for event in events]
    kinds = [["k", str(kind)] for kind in sorted({event["kind"] for event in events})]
    return make_event(
        key,
        kind=5,
        tags=[*targets, *kinds, *tags],
        content="delete " + unique_text(),
        created_at=recent_past_timestamp() + offset,
    )


def _addressable(key, offset, identifier="slot", kind=30023):
    return make_event(
        key,
        kind=kind,
        tags=[["d", identifier]],
        content=unique_text(),
        created_at=recent_past_timestamp() + offset,
    )


def _address(event):
    identifier = next((t[1] for t in event["tags"] if t[0] == "d"), "")
    return ["a", f"{event['kind']}:{event['pubkey']}:{identifier}"]


@pytest.mark.nip("09", level="SHOULD")
async def test_deletion_by_author_removes_events(relay_url, key):
    first, second, keep = _note(key), _note(key), _note(key)
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, first, second, keep)
        await publish_accepted(client, _deletion(key, first, second))
        assert await ids_still_returned(client, first, second, keep) == {keep["id"]}


@pytest.mark.nip("09", level="SHOULD")
async def test_deletion_by_other_author_is_ignored(relay_url, key, other_key):
    mine = _note(key)
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, mine)
        await client.publish(_deletion(other_key, mine))
        assert await ids_still_returned(client, mine) == {mine["id"]}


@pytest.mark.nip("09", level="SHOULD")
async def test_deletion_request_is_stored_and_delivered(relay_url, key):
    note = _note(key)
    request = _deletion(key, note)
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, note)
        await client.req("live", {"authors": [key.pubkey], "kinds": [5]})
        await publish_accepted(client, request)
        assert await client.next_event("live") == request
        assert await query_once(client, {"authors": [key.pubkey], "kinds": [5]}) == [request]


@pytest.mark.nip("09", level="SHOULD")
async def test_deleted_event_is_not_published_again(relay_url, key):
    note = _note(key)
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, note, _deletion(key, note))
        await client.req("live", {"authors": [key.pubkey], "kinds": [1]})
        await client.publish(note)
        assert await ids_still_returned(client, note) == set()
        await client.expect_no_event("live")


@pytest.mark.nip("09")
@pytest.mark.unspecified
async def test_deleted_event_gets_ok_false(relay_url, key):
    note = _note(key)
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, note, _deletion(key, note))
        ok = await client.publish(note)
    assert not ok.accepted
    assert_reason_prefix(ok)


@pytest.mark.nip("09", level="SHOULD")
async def test_event_referenced_before_arrival_is_not_published(relay_url, key):
    note = _note(key)
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, _deletion(key, note))
        await client.publish(note)
        assert await ids_still_returned(client, note) == set()


@pytest.mark.nip("09", level="SHOULD")
async def test_deletion_by_other_before_arrival_does_not_block(relay_url, key, other_key):
    note = _note(key)
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, _deletion(other_key, note))
        await publish_accepted(client, note)
        assert await ids_still_returned(client, note) == {note["id"]}


@pytest.mark.nip("09", level="DEFINITION")
async def test_deletion_of_deletion_has_no_effect(relay_url, key):
    note = _note(key)
    request = _deletion(key, note)
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, note, request)
        await client.publish(_deletion(key, request, offset=200))
        assert await ids_still_returned(client, request) == {request["id"]}


@pytest.mark.nip("09", level="SHOULD")
@pytest.mark.parametrize("kind", [30023, 39999])
async def test_a_tag_removes_addressable(relay_url, key, kind):
    target = _addressable(key, 0, kind=kind)
    other_d = _addressable(key, 0, identifier="other", kind=kind)
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, target, other_d)
        await publish_accepted(client, _deletion(key, tags=[_address(target)]))
        assert await ids_still_returned(client, target, other_d) == {other_d["id"]}


@pytest.mark.nip("09", level="SHOULD")
async def test_a_tag_blocks_older_versions_only(relay_url, key):
    original = _addressable(key, 0)
    older, newer = _addressable(key, 50), _addressable(key, 200)
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, original)
        await publish_accepted(client, _deletion(key, tags=[_address(original)], offset=100))
        await client.publish(original)
        await client.publish(older)
        assert await query_once(client, {"authors": [key.pubkey], "kinds": [30023]}) == []
        await publish_accepted(client, newer)
        assert await query_once(client, {"authors": [key.pubkey], "kinds": [30023]}) == [newer]


@pytest.mark.nip("09", level="SHOULD")
async def test_a_tag_keeps_newer_version(relay_url, key):
    newer = _addressable(key, 200)
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, newer)
        await publish_accepted(client, _deletion(key, tags=[_address(newer)], offset=100))
        assert await ids_still_returned(client, newer) == {newer["id"]}


@pytest.mark.nip("09")
@pytest.mark.unspecified
async def test_a_tag_includes_same_timestamp(relay_url, key):
    version = _addressable(key, 100)
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, version)
        await publish_accepted(client, _deletion(key, tags=[_address(version)], offset=100))
        assert await ids_still_returned(client, version) == set()


@pytest.mark.nip("01", "09", level="SHOULD")
@pytest.mark.parametrize("kind", [0, 10000])
async def test_a_tag_removes_replaceable(relay_url, key, kind):
    version = make_event(key, kind=kind, content=unique_text(), created_at=recent_past_timestamp())
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, version)
        await publish_accepted(client, _deletion(key, tags=[["a", f"{kind}:{key.pubkey}:"]]))
        assert await ids_still_returned(client, version) == set()


@pytest.mark.nip("09", level="SHOULD")
async def test_a_tag_of_other_author_is_ignored(relay_url, key, other_key):
    mine = _addressable(key, 0)
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, mine)
        await client.publish(_deletion(other_key, tags=[_address(mine)]))
        assert await ids_still_returned(client, mine) == {mine["id"]}
        newer = _addressable(key, 10)
        await publish_accepted(client, newer)
        assert ids(await query_once(client, {"authors": [key.pubkey]})) == [newer["id"]]


@pytest.mark.nip("01", "09", level="MUST")
@pytest.mark.parametrize(
    "tag",
    [["e"], ["e", "xyz"], ["a", "x"], ["a", "1:nobody:"], ["a", ":" * 100], ["k", "1"]],
    ids=["e-no-value", "e-not-id", "a-one-part", "a-bad-pubkey", "a-colons", "k-only"],
)
async def test_odd_deletion_tags_get_ok(relay_url, key, tag):
    note = _note(key)
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, note)
        await client.publish(_deletion(key, tags=[tag]))
        assert await ids_still_returned(client, note) == {note["id"]}
