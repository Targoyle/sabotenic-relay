import pytest

from ..nostr.event import make_event
from .helpers import open_relay, publish_accepted, recent_past_timestamp, unique_text


def _note(key, kind=1, offset=0, tags=()):
    return make_event(
        key,
        kind=kind,
        tags=tags,
        content=unique_text(),
        created_at=recent_past_timestamp() + offset,
    )


@pytest.mark.nip("01", level="SHOULD")
@pytest.mark.parametrize("separate", [False, True], ids=["same-connection", "other-connection"])
async def test_new_event_is_delivered_after_eose(relay_url, key, separate):
    event = _note(key)
    async with await open_relay(relay_url) as subscriber, await open_relay(relay_url) as other:
        assert await subscriber.req("live", {"authors": [key.pubkey]}) == []
        await publish_accepted(other if separate else subscriber, event)
        assert await subscriber.next_event("live") == event


@pytest.mark.nip("01", level="DEFINITION")
async def test_non_matching_event_is_not_delivered(relay_url, key):
    other_kind, match = _note(key, kind=6), _note(key, kind=1)
    async with await open_relay(relay_url) as client:
        await client.req("live", {"authors": [key.pubkey], "kinds": [1]})
        await publish_accepted(client, other_kind, match)
        assert await client.next_event("live") == match
        await client.expect_no_event("live")


@pytest.mark.nip("01", level="DEFINITION")
async def test_since_and_until_apply_to_new_events(relay_url, key):
    base = recent_past_timestamp()
    filter_ = {"authors": [key.pubkey], "since": base + 10, "until": base + 20}
    outside = [_note(key, offset=9), _note(key, offset=21)]
    inside = _note(key, offset=10)
    async with await open_relay(relay_url) as client:
        await client.req("live", filter_)
        await publish_accepted(client, *outside, inside)
        assert await client.next_event("live") == inside
        await client.expect_no_event("live")


@pytest.mark.nip("01", level="DEFINITION")
async def test_close_stops_delivery(relay_url, key):
    async with await open_relay(relay_url) as client:
        await client.req("closed", {"authors": [key.pubkey]})
        await client.req("witness", {"authors": [key.pubkey]})
        await client.close_subscription("closed")
        event = _note(key)
        await publish_accepted(client, event)
        assert await client.next_event("witness") == event
        await client.expect_no_event("closed")


@pytest.mark.nip("01", level="DEFINITION")
async def test_same_subscription_id_replaces(relay_url, key):
    async with await open_relay(relay_url) as client:
        await client.req("s", {"authors": [key.pubkey], "kinds": [1]})
        await client.req("s", {"authors": [key.pubkey], "kinds": [6]})
        old_kind, new_kind = _note(key, kind=1), _note(key, kind=6)
        await publish_accepted(client, old_kind, new_kind)
        assert await client.next_event("s") == new_kind
        await client.expect_no_event("s")


@pytest.mark.nip("01", level="MUST")
async def test_subscriptions_are_delivered_separately(relay_url, key):
    async with await open_relay(relay_url) as client:
        await client.req("ones", {"authors": [key.pubkey], "kinds": [1]})
        await client.req("sixes", {"authors": [key.pubkey], "kinds": [6]})
        await client.req("both", {"authors": [key.pubkey], "kinds": [1, 6]})
        one, six = _note(key, kind=1), _note(key, kind=6)
        await publish_accepted(client, one, six)
        assert await client.next_event("ones") == one
        assert await client.next_event("sixes") == six
        both = [await client.next_event("both"), await client.next_event("both")]
        assert {e["id"] for e in both} == {one["id"], six["id"]}
        for subscription_id in ("ones", "sixes", "both"):
            await client.expect_no_event(subscription_id, quiet=0.1)


@pytest.mark.nip("01", level="MUST")
async def test_subscription_ids_are_per_connection(relay_url, key):
    async with await open_relay(relay_url) as first, await open_relay(relay_url) as second:
        await first.req("same", {"authors": [key.pubkey], "kinds": [1]})
        await second.req("same", {"authors": [key.pubkey], "kinds": [6]})
        one, six = _note(key, kind=1), _note(key, kind=6)
        await publish_accepted(first, one, six)
        assert await first.next_event("same") == one
        assert await second.next_event("same") == six
        await first.expect_no_event("same")
        await second.expect_no_event("same")

        await first.close_subscription("same")
        another = _note(key, kind=6, offset=1)
        await publish_accepted(first, another)
        assert await second.next_event("same") == another


@pytest.mark.nip("01")
@pytest.mark.unspecified
async def test_overlapping_filters_deliver_once(relay_url, key):
    async with await open_relay(relay_url) as client:
        await client.req("s", {"authors": [key.pubkey]}, {"authors": [key.pubkey], "kinds": [1]})
        event = _note(key)
        await publish_accepted(client, event)
        assert await client.next_event("s") == event
        await client.expect_no_event("s")


@pytest.mark.nip("01", level="MUST")
async def test_limit_is_ignored_after_initial_query(relay_url, key):
    async with await open_relay(relay_url) as client:
        await client.req("s", {"authors": [key.pubkey], "limit": 1})
        events = [_note(key, offset=offset) for offset in range(3)]
        await publish_accepted(client, *events)
        got = [await client.next_event("s") for _ in events]
    assert {e["id"] for e in got} == {e["id"] for e in events}


@pytest.mark.nip("01", level="SHOULD")
async def test_tag_subscription_receives_new_events(relay_url, key):
    value = unique_text()
    async with await open_relay(relay_url) as client:
        await client.req("s", {"#t": [value]})
        miss = _note(key, tags=[["T", value]])
        hit = _note(key, tags=[["t", "x"], ["t", value]])
        await publish_accepted(client, miss, hit)
        assert await client.next_event("s") == hit
        await client.expect_no_event("s")


@pytest.mark.nip("01")
@pytest.mark.unspecified
async def test_close_unknown_subscription_is_harmless(relay_url, key):
    async with await open_relay(relay_url) as client:
        await client.close_subscription("never-opened")
        await publish_accepted(client, _note(key))
