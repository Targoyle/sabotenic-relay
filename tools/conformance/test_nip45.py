import secrets

import pytest

from ..nostr.client import Closed
from ..nostr.event import Key, make_event
from ..nostr.hll import decode_hll, offset_of_filter, sketch_of
from .helpers import open_relay, publish_accepted, recent_past_timestamp, unique_text


def _note(key, offset=0, kind=1, tags=()):
    return make_event(
        key,
        kind=kind,
        tags=tags,
        content=unique_text(),
        created_at=recent_past_timestamp() + offset,
    )


async def _count(client, *filters):
    result = await client.count(f"c-{unique_text()}", *filters)
    assert type(result["count"]) is int
    assert not result.get("approximate")
    return result["count"]


@pytest.mark.nip("45", level="DEFINITION")
async def test_count(relay_url, key):
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, *(_note(key, offset) for offset in range(5)))
        await client.send(["COUNT", "q", {"authors": [key.pubkey]}])
        reply = await client.recv(lambda m: m[0] in ("COUNT", "CLOSED"))
    assert reply[:2] == ["COUNT", "q"]
    assert reply[2]["count"] == 5


@pytest.mark.nip("45", level="DEFINITION")
async def test_count_zero(relay_url, key):
    async with await open_relay(relay_url) as client:
        assert await _count(client, {"authors": [key.pubkey]}) == 0


@pytest.mark.nip("45", level="DEFINITION")
async def test_count_with_multiple_filters(relay_url, key, other_key):
    mine = [_note(key, kind=1), _note(key, kind=6)]
    theirs = _note(other_key)
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, *mine, theirs)
        got = await _count(
            client,
            {"authors": [key.pubkey]},
            {"authors": [key.pubkey], "kinds": [1]},
            {"authors": [other_key.pubkey]},
        )
    assert got == 3


@pytest.mark.nip("45", level="DEFINITION")
async def test_count_with_tag_filter(relay_url, key):
    value = unique_text()
    async with await open_relay(relay_url) as client:
        await publish_accepted(
            client, _note(key, tags=[["t", value]]), _note(key, tags=[["t", "x"]])
        )
        assert await _count(client, {"#t": [value]}) == 1


async def _check_hll(client, filter_, pubkeys):
    result = await client.count(f"hll-{unique_text()}", filter_)
    assert result["count"] == len(pubkeys)
    if "hll" not in result:
        pytest.skip("対象リレーは hll を返さない")
    expected = sketch_of(pubkeys, offset_of_filter(filter_))
    assert decode_hll(result["hll"]) == expected, filter_


def _targets_with_every_offset(form):
    return [
        form.format(f"{secrets.token_hex(16)}{digit:x}{secrets.token_hex(16)[1:]}")
        for digit in range(16)
    ]


@pytest.mark.nip("45", level="DEFINITION")
@pytest.mark.parametrize(
    ("tag", "kind", "form"),
    [
        ("e", 7, "{}"),
        ("e", 6, "{}"),
        ("q", 1111, "{}"),
        ("e", 1, "{}"),
        ("E", 1111, "{}"),
        ("p", 3, "{}"),
        ("a", 7, "30023:{}:post"),
        ("a", 7, "10002:{}:"),
        ("t", 1, "topic-{}"),
    ],
)
async def test_hll_equals_independent_implementation(relay_url, tag, kind, form):
    targets = _targets_with_every_offset(form)
    pubkeys_of = {target: [] for target in targets}
    events = []
    for author in range(8):
        key = Key.random()
        chosen = [target for at, target in enumerate(targets) if (author + at) % 3]
        events.append(_note(key, kind=kind, tags=[[tag, target] for target in chosen]))
        for target in chosen:
            pubkeys_of[target].append(key.pubkey)
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, *events)
        for target, pubkeys in pubkeys_of.items():
            await _check_hll(client, {f"#{tag}": [target], "kinds": [kind]}, pubkeys)


@pytest.mark.nip("45", level="DEFINITION")
async def test_hll_offset_comes_from_the_first_tag_condition(relay_url):
    low, high = "0" * 32, "f" * 32
    event_id, pubkey = secrets.token_hex(16) + low, secrets.token_hex(16) + high
    keys = [Key.random() for _ in range(8)]
    tags = [["e", event_id], ["p", pubkey]]
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, *(_note(key, kind=7, tags=tags) for key in keys))
        pubkeys = [key.pubkey for key in keys]
        await _check_hll(client, {"#e": [event_id], "#p": [pubkey]}, pubkeys)
        await _check_hll(client, {"#p": [pubkey], "#e": [event_id]}, pubkeys)


@pytest.mark.nip("45", level="DEFINITION")
async def test_hll_of_nothing_is_all_zero(relay_url):
    async with await open_relay(relay_url) as client:
        await _check_hll(client, {"#e": [secrets.token_hex(32)], "kinds": [7]}, [])


@pytest.mark.nip("45")
@pytest.mark.unspecified
async def test_count_ignores_limit(relay_url, key):
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, *(_note(key, offset) for offset in range(3)))
        assert await _count(client, {"authors": [key.pubkey], "limit": 1}) == 3


@pytest.mark.nip("09", "45")
@pytest.mark.unspecified
async def test_count_excludes_replaced_and_deleted(relay_url, key):
    note = _note(key)
    old = make_event(key, kind=10000, content="old", created_at=recent_past_timestamp())
    new = make_event(key, kind=10000, content="new", created_at=recent_past_timestamp() + 1)
    deletion = make_event(
        key, kind=5, tags=[["e", note["id"]]], created_at=recent_past_timestamp() + 2
    )
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, note, old, new, deletion)
        assert await _count(client, {"authors": [key.pubkey], "kinds": [1]}) == 0
        assert await _count(client, {"authors": [key.pubkey], "kinds": [10000]}) == 1


@pytest.mark.nip("45")
@pytest.mark.unspecified
async def test_count_does_not_subscribe(relay_url, key):
    async with await open_relay(relay_url) as client:
        await client.req("witness", {"authors": [key.pubkey]})
        await client.count("counted", {"authors": [key.pubkey]})
        event = _note(key)
        await publish_accepted(client, event)
        assert await client.next_event("witness") == event
        await client.expect_no_event("counted")


@pytest.mark.nip("45")
@pytest.mark.unspecified
async def test_bad_count_is_closed(relay_url):
    async with await open_relay(relay_url) as client:
        with pytest.raises(Closed) as error:
            await client.count("bad", {"kinds": "x"})
    assert ":" in error.value.message
