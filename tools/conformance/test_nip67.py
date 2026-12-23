import pytest

from ..nostr.client import is_for
from ..nostr.event import make_event
from ..nostr.nip11 import fetch_relay_info
from .helpers import (
    ids,
    open_relay,
    publish_accepted,
    publish_in_batches,
    recent_past_timestamp,
    unique_text,
)

LARGEST_LIMIT_TO_FILL = 1000


@pytest.fixture(scope="module")
def information(relay_url):
    return fetch_relay_info(relay_url)


@pytest.fixture(autouse=True)
def _relay_sends_hints(information):
    if 67 not in information.get("supported_nips", []):
        pytest.skip("対象リレーは NIP-67 に対応していない")


def _notes(key, count, tags=()):
    start = recent_past_timestamp()
    return [
        make_event(key, tags=tags, content=unique_text(), created_at=start + offset)
        for offset in range(count)
    ]


async def _stored(client, *filters):
    subscription_id = f"h-{unique_text()}"
    await client.send(["REQ", subscription_id, *filters])
    events = []
    while True:
        message = await client.recv(lambda m: is_for(m, subscription_id, "EVENT", "EOSE", "CLOSED"))
        if message[0] != "EVENT":
            break
        events.append(message[2])
    assert message[0] == "EOSE", message
    await client.close_subscription(subscription_id)
    return events, _hints(client, message)


def _hints(client, eose):
    assert len(eose) in (2, 3), eose
    hints = eose[2] if len(eose) == 3 else []
    assert isinstance(hints, list) and all(isinstance(hint, str) for hint in hints), eose
    assert not {"finish", "more"} <= set(hints), eose
    assert "auth" not in hints or client.challenge is not None, eose
    return [hint for hint in hints if hint != "auth"]


@pytest.mark.nip("67", level="DEFINITION")
async def test_finish_is_sent_only_with_every_match(relay_url, key):
    notes = _notes(key, 5, tags=[["t", key.pubkey]])
    newest_first = ids(reversed(notes))
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, *notes)
        for conditions in (
            {"authors": [key.pubkey]},
            {"authors": [key.pubkey], "kinds": [1]},
            {"#t": [key.pubkey]},
            {"ids": newest_first},
        ):
            for limit in range(1, 8):
                events, hints = await _stored(client, {**conditions, "limit": limit})
                assert ids(events) == newest_first[:limit]
                assert "more" not in hints or limit < 5, (conditions, limit)
                assert "finish" not in hints or limit >= 5, (conditions, limit)


@pytest.mark.nip("67")
@pytest.mark.unspecified
async def test_finish_is_sent_when_matches_are_fewer_than_limit(relay_url, key):
    notes = _notes(key, 3)
    async with await open_relay(relay_url) as client:
        assert await _stored(client, {"authors": [key.pubkey]}) == ([], ["finish"])
        await publish_accepted(client, *notes)
        for filters in (
            [{"authors": [key.pubkey]}],
            [{"ids": ids(notes)}],
            [{"ids": [*ids(notes), "0" * 64]}],
            [{"authors": [key.pubkey], "kinds": [1]}, {"ids": ids(notes)}],
        ):
            events, hints = await _stored(client, *filters)
            assert sorted(ids(events)) == sorted(ids(notes))
            assert hints == ["finish"], filters


@pytest.mark.nip("67")
@pytest.mark.unspecified
async def test_exactly_limit_matches_are_finished(relay_url, key, information):
    if 29 in information.get("supported_nips", []):
        pytest.skip("グループの閲覧を制限するリレーは、残りの有無を伝えないことがある")
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, *_notes(key, 3))
        notes = {"authors": [key.pubkey], "kinds": [1]}
        _, hints = await _stored(client, {**notes, "limit": 3})
        assert hints == ["finish"]
        _, hints = await _stored(client, {**notes, "limit": 2})
        assert hints == ["more"]


@pytest.mark.nip("67", level="DEFINITION")
async def test_capped_limit_is_not_finished(relay_url, key, information):
    max_limit = information.get("limitation", {}).get("max_limit")
    if max_limit is None or max_limit > LARGEST_LIMIT_TO_FILL:
        pytest.skip(f"`max_limit` が無いか {LARGEST_LIMIT_TO_FILL} を超えている: {max_limit}")
    notes = _notes(key, max_limit + 1)
    everything = {"authors": [key.pubkey], "limit": max_limit + 100}
    async with await open_relay(relay_url) as client:
        await publish_in_batches(client, notes)
        events, hints = await _stored(client, everything)
        assert "finish" not in hints or len(events) == len(notes)
        assert "more" not in hints or len(events) < len(notes)

        seen = set(ids(events))
        while "finish" not in hints:
            until = min(event["created_at"] for event in events)
            events, hints = await _stored(client, {**everything, "until": until})
            assert set(ids(events)) - seen or "finish" in hints
            seen |= set(ids(events))
        assert seen == set(ids(notes))


@pytest.mark.nip("67", level="DEFINITION")
async def test_limit_zero_is_not_finished_while_events_are_stored(relay_url, key):
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, *_notes(key, 1))
        events, hints = await _stored(client, {"authors": [key.pubkey], "limit": 0})
        assert events == []
        assert "finish" not in hints


@pytest.mark.nip("67", level="DEFINITION")
async def test_hint_does_not_stop_delivery(relay_url, key):
    async with await open_relay(relay_url) as client:
        await client.send(["REQ", "live", {"authors": [key.pubkey]}])
        eose = await client.recv(lambda m: is_for(m, "live", "EOSE", "CLOSED"))
        assert eose[0] == "EOSE", eose
        _hints(client, eose)
        [event] = _notes(key, 1)
        await publish_accepted(client, event)
        assert await client.next_event("live") == event
