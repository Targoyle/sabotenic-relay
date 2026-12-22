import pytest

from ..nostr.client import is_for
from ..nostr.event import make_event
from .helpers import (
    ids,
    open_relay,
    publish_accepted,
    publish_in_batches,
    query_once,
    recent_past_timestamp,
    unique_text,
)

STORED_BEFORE_QUERY = 1000
QUERY_LIMIT = 500
BULK_CONTENT = "x" * 4000


def _note(key, offset=0, kind=1, tags=(), content=""):
    return make_event(
        key,
        kind=kind,
        tags=tags,
        content=content or unique_text(),
        created_at=recent_past_timestamp() + offset,
    )


async def _matched(client, *filters):
    return set(ids(await query_once(client, *filters)))


@pytest.mark.nip("01", level="MUST")
async def test_no_match_gets_eose(relay_url, key):
    async with await open_relay(relay_url) as client:
        assert await client.req("none", {"authors": [key.pubkey]}) == []


@pytest.mark.nip("01", level="DEFINITION")
async def test_ids(relay_url, key):
    first, second, third = (_note(key) for _ in range(3))
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, first, second, third)
        got = await _matched(client, {"ids": [first["id"], third["id"], "0" * 64]})
    assert got == {first["id"], third["id"]}


@pytest.mark.nip("01", level="DEFINITION")
async def test_authors(relay_url, key, other_key):
    mine, theirs = _note(key), _note(other_key)
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, mine, theirs)
        assert await _matched(client, {"authors": [key.pubkey]}) == {mine["id"]}
        both = await _matched(client, {"authors": [key.pubkey, other_key.pubkey]})
    assert both == {mine["id"], theirs["id"]}


@pytest.mark.nip("01", level="DEFINITION")
async def test_kinds(relay_url, key):
    first, second, third = _note(key, kind=1), _note(key, kind=6), _note(key, kind=7)
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, first, second, third)
        got = await _matched(client, {"authors": [key.pubkey], "kinds": [1, 7]})
    assert got == {first["id"], third["id"]}


@pytest.mark.nip("01", level="DEFINITION")
@pytest.mark.parametrize("name", ["e", "p", "t", "Z"])
async def test_tag_filter(relay_url, key, name):
    wanted, other, unused = (unique_text() * 4 for _ in range(3))
    first = _note(key, tags=[[name, wanted]])
    second = _note(key, tags=[[name, unused], [name, other]])
    third = _note(key, tags=[[name, unused]])
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, first, second, third)
        got = await _matched(client, {f"#{name}": [wanted, other]})
    assert got == {first["id"], second["id"]}


@pytest.mark.nip("01", level="DEFINITION")
async def test_tag_names_are_case_sensitive(relay_url, key):
    value = unique_text()
    lower = _note(key, tags=[["t", value]])
    upper = _note(key, tags=[["T", value]])
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, lower, upper)
        assert await _matched(client, {"#t": [value]}) == {lower["id"]}
        assert await _matched(client, {"#T": [value]}) == {upper["id"]}


@pytest.mark.nip("01", level="DEFINITION")
async def test_tag_values_are_exact(relay_url, key):
    value = "Value" + unique_text()
    event = _note(key, tags=[["t", value]])
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, event)
        for other in (value.lower(), value[:-1], value + "x", ""):
            assert await _matched(client, {"#t": [other], "authors": [key.pubkey]}) == set()


@pytest.mark.nip("01", level="DEFINITION")
@pytest.mark.parametrize("value", ["", "x" * 2000, "日本語 の値\n"], ids=["empty", "long", "utf8"])
async def test_unusual_tag_values(relay_url, key, value):
    event = _note(key, tags=[["t", value]])
    similar = _note(key, tags=[["t", value + "y"]])
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, event, similar)
        got = await _matched(client, {"#t": [value], "authors": [key.pubkey]})
    assert got == {event["id"]}


@pytest.mark.nip("01", level="DEFINITION")
async def test_only_first_tag_value_is_indexed(relay_url, key):
    first, second = unique_text(), unique_text()
    event = _note(key, tags=[["t", first, second]])
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, event)
        assert await _matched(client, {"#t": [first]}) == {event["id"]}
        assert await _matched(client, {"#t": [second]}) == set()


@pytest.mark.nip("01", level="DEFINITION")
@pytest.mark.parametrize(
    ("since", "until", "expected"),
    [
        pytest.param(10, None, [10, 20], id="since-inclusive"),
        pytest.param(11, None, [20], id="since-after"),
        pytest.param(None, 10, [0, 10], id="until-inclusive"),
        pytest.param(None, 9, [0], id="until-before"),
        pytest.param(10, 10, [10], id="since-equals-until"),
        pytest.param(0, 20, [0, 10, 20], id="both-ends"),
        pytest.param(20, 0, [], id="since-after-until"),
    ],
)
async def test_since_and_until(relay_url, key, since, until, expected):
    base = recent_past_timestamp()
    events = {
        offset: make_event(key, created_at=base + offset, content=str(offset))
        for offset in (0, 10, 20)
    }
    filter_ = {"authors": [key.pubkey]}
    if since is not None:
        filter_["since"] = base + since
    if until is not None:
        filter_["until"] = base + until
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, *events.values())
        assert await _matched(client, filter_) == {events[offset]["id"] for offset in expected}


@pytest.mark.nip("01", level="DEFINITION")
async def test_conditions_are_and(relay_url, key, other_key):
    value = unique_text()
    target = _note(key, kind=1, tags=[["t", value], ["r", "x"]])
    misses = [
        _note(other_key, kind=1, tags=[["t", value], ["r", "x"]]),
        _note(key, kind=6, tags=[["t", value], ["r", "x"]]),
        _note(key, kind=1, tags=[["t", value]]),
        _note(key, kind=1, tags=[["r", "x"]]),
    ]
    filter_ = {"authors": [key.pubkey], "kinds": [1], "#t": [value], "#r": ["x"]}
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, target, *misses)
        assert await _matched(client, filter_) == {target["id"]}


@pytest.mark.nip("01", level="DEFINITION")
async def test_multiple_filters_are_or(relay_url, key, other_key):
    first, second, third = _note(key, kind=1), _note(other_key, kind=6), _note(key, kind=7)
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, first, second, third)
        got = await _matched(
            client,
            {"authors": [key.pubkey], "kinds": [1]},
            {"authors": [other_key.pubkey]},
        )
    assert got == {first["id"], second["id"]}


@pytest.mark.nip("01")
@pytest.mark.unspecified
async def test_overlapping_filters_return_once(relay_url, key):
    event = _note(key)
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, event)
        got = await query_once(client, {"authors": [key.pubkey]}, {"ids": [event["id"]]})
    assert got == [event]


@pytest.mark.nip("01", level="MUST")
@pytest.mark.parametrize(
    "empty",
    [{"ids": []}, {"authors": []}, {"kinds": []}, {"#t": []}],
    ids=["ids", "authors", "kinds", "tag"],
)
async def test_empty_list_matches_nothing(relay_url, key, empty):
    event = _note(key, tags=[["t", unique_text()]])
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, event)
        assert await query_once(client, {"authors": [key.pubkey], **empty}) == []


@pytest.mark.nip("01", level="DEFINITION")
async def test_empty_list_filter_does_not_block_others(relay_url, key):
    event = _note(key)
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, event)
        got = await query_once(client, {"kinds": []}, {"ids": [event["id"]]})
    assert got == [event]


@pytest.mark.nip("01", level="SHOULD")
async def test_limit_returns_newest_in_order(relay_url, key):
    events = [_note(key, offset) for offset in (30, 10, 50, 20, 40)]
    newest = sorted(events, key=lambda e: -e["created_at"])[:3]
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, *events)
        assert await query_once(client, {"authors": [key.pubkey], "limit": 3}) == newest


@pytest.mark.nip("01", level="SHOULD")
async def test_limit_ties_are_ordered_by_id(relay_url, key):
    events = [_note(key, 0) for _ in range(6)]
    by_id = sorted(events, key=lambda e: e["id"])
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, *events)
        assert await query_once(client, {"authors": [key.pubkey], "limit": 4}) == by_id[:4]


@pytest.mark.nip("01", level="SHOULD")
async def test_limit_larger_than_matches(relay_url, key):
    events = [_note(key, offset) for offset in range(3)]
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, *events)
        assert await query_once(client, {"authors": [key.pubkey], "limit": 100}) == events[::-1]


@pytest.mark.nip("01", level="DEFINITION")
async def test_limit_applies_to_each_filter(relay_url, key, other_key):
    mine = [_note(key, offset) for offset in (0, 1)]
    theirs = [_note(other_key, offset) for offset in (2, 3)]
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, *mine, *theirs)
        got = await _matched(
            client,
            {"authors": [key.pubkey], "limit": 1},
            {"authors": [other_key.pubkey], "limit": 1},
        )
    assert got == {mine[1]["id"], theirs[1]["id"]}


@pytest.mark.nip("01")
@pytest.mark.unspecified
async def test_order_without_limit(relay_url, key):
    events = [_note(key, offset) for offset in (30, 10, 50, 20, 40)] + [_note(key, 30)]
    expected = sorted(events, key=lambda e: (-e["created_at"], e["id"]))
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, *events)
        assert await query_once(client, {"authors": [key.pubkey]}) == expected


@pytest.mark.nip("01", level="MUST")
async def test_limit_zero_returns_no_stored_events(relay_url, key):
    old = _note(key)
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, old)
        assert await client.req("live", {"authors": [key.pubkey], "limit": 0}) == []
        new = _note(key, 1)
        await publish_accepted(client, new)
        assert await client.next_event("live") == new


async def _next_of_query(client, subscription_id):
    return await client.recv(lambda m: is_for(m, subscription_id, "EVENT", "EOSE", "CLOSED"))


@pytest.mark.nip("01", level="SHOULD")
async def test_events_arriving_during_query_follow_eose(relay_url, key):
    base = recent_past_timestamp()
    stored = [
        make_event(key, created_at=base + 1 + number, content=f"{number} {BULK_CONTENT}")
        for number in range(STORED_BEFORE_QUERY)
    ]
    late = [_note(key, offset=number - 10) for number in range(5)]
    async with await open_relay(relay_url) as publisher, await open_relay(relay_url) as reader:
        await publish_in_batches(publisher, stored)
        await reader.send(["REQ", "s", {"authors": [key.pubkey], "limit": QUERY_LIMIT}])
        message = await _next_of_query(reader, "s")
        await publish_in_batches(publisher, late)
        before_eose = []
        while message[0] == "EVENT":
            before_eose.append(message[2]["id"])
            message = await _next_of_query(reader, "s")
        assert message[0] == "EOSE", message
        mixed = set(before_eose) & set(ids(late))
        assert not mixed, f"問い合わせの最中に届いたイベントが EOSE の前に混ざった: {len(mixed)} 件"
        assert len(before_eose) <= QUERY_LIMIT
        waiting = set(ids(late))
        while waiting:
            waiting.discard((await reader.next_event("s"))["id"])
