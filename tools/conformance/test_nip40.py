import asyncio
import time

import pytest

from ..nostr.event import make_event
from .helpers import (
    assert_reason_prefix,
    ids_still_returned,
    now,
    open_relay,
    publish_accepted,
    query_once,
    unique_text,
)


def _expiring(key, expiration, kind=1):
    return make_event(
        key,
        kind=kind,
        tags=[["expiration", str(expiration)]],
        content=unique_text(),
        created_at=now() - 100,
    )


CLOCK_DIFFERENCE_ALLOWED = 1.0


async def _wait_until(timestamp):
    await asyncio.sleep(max(0.0, timestamp - time.time()) + CLOCK_DIFFERENCE_ALLOWED)


@pytest.mark.nip("40", level="SHOULD")
async def test_already_expired_event_is_dropped(relay_url, key):
    event = _expiring(key, now() - 10)
    async with await open_relay(relay_url) as client:
        await client.req("live", {"authors": [key.pubkey]})
        ok = await client.publish(event)
        assert not ok.accepted
        assert_reason_prefix(ok)
        assert await ids_still_returned(client, event) == set()
        await client.expect_no_event("live")


@pytest.mark.nip("40", level="DEFINITION")
async def test_future_expiration_is_accepted(relay_url, key):
    event = _expiring(key, now() + 3600)
    async with await open_relay(relay_url) as client:
        await client.req("live", {"authors": [key.pubkey]})
        await publish_accepted(client, event)
        assert await client.next_event("live") == event
        assert await query_once(client, {"ids": [event["id"]]}) == [event]


@pytest.mark.nip("40", level="SHOULD")
async def test_expired_event_is_not_sent(relay_url, key):
    expiration = now() + 3
    event = _expiring(key, expiration)
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, event)
        assert await query_once(client, {"ids": [event["id"]]}) == [event]
        await _wait_until(expiration)
        assert await query_once(client, {"ids": [event["id"]]}) == []
        assert await query_once(client, {"authors": [key.pubkey], "limit": 10}) == []


@pytest.mark.nip("40", level="SHOULD")
async def test_expired_event_resent_gets_ok_false(relay_url, key):
    expiration = now() + 3
    event = _expiring(key, expiration)
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, event)
        await _wait_until(expiration)
        ok = await client.publish(event)
    assert not ok.accepted, ok.message
    assert_reason_prefix(ok)


@pytest.mark.nip("40", "45")
@pytest.mark.unspecified
async def test_expired_event_is_not_counted(relay_url, key):
    expiration = now() + 3
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, _expiring(key, expiration))
        await _wait_until(expiration)
        assert (await client.count("c", {"authors": [key.pubkey]}))["count"] == 0


@pytest.mark.nip("40", level="SHOULD")
async def test_expired_ephemeral_is_dropped(relay_url, key):
    event = _expiring(key, now() - 10, kind=20001)
    async with await open_relay(relay_url) as client:
        await client.req("live", {"authors": [key.pubkey]})
        await client.publish(event)
        await client.expect_no_event("live")


@pytest.mark.nip("40", level="DEFINITION")
async def test_ephemeral_with_future_expiration_is_not_stored(relay_url, key):
    event = _expiring(key, now() + 3600, kind=20001)
    async with await open_relay(relay_url) as client:
        await client.req("live", {"authors": [key.pubkey]})
        await publish_accepted(client, event)
        assert await client.next_event("live") == event
        assert await query_once(client, {"ids": [event["id"]]}) == []


@pytest.mark.nip("40")
@pytest.mark.unspecified
@pytest.mark.parametrize("value", ["soon", "", "-1", "1e3"])
async def test_unreadable_expiration_is_ignored(relay_url, key, value):
    event = make_event(key, tags=[["expiration", value]], content=unique_text())
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, event)
        assert await query_once(client, {"ids": [event["id"]]}) == [event]
