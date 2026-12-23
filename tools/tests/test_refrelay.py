import contextlib
import random
import time

import pytest

from ..nostr.client import Closed, RelayClient, SyncRefused
from ..nostr.event import Key, make_event
from ..nostr.negentropy import SMALLEST_FRAME_SIZE_LIMIT, item_of
from ..nostr.nip11 import fetch_relay_info
from ..nostr.nip42 import is_auth_required, is_restricted, make_auth_event
from ..nostr.nip59 import make_gift_wrap
from ..nostr.nip62 import ALL_RELAYS, make_vanish_request
from ..nostr.nip77 import synchronize
from ..refrelay.spawn import spawn_refrelay

MEMBER = Key.from_label("refrelay member")
STRANGER = Key.from_label("refrelay stranger")
AUTHOR = Key.from_label("refrelay author")


@contextlib.asynccontextmanager
async def connected(*options):
    with spawn_refrelay(*options) as url:
        async with await RelayClient.open(url) as client:
            yield url, client


async def reason_of_refusal(request):
    with pytest.raises((Closed, SyncRefused)) as error:
        await request
    return getattr(error.value, "message", None) or error.value.reason


async def test_every_request_needs_auth_when_required():
    async with connected("--auth-required") as (url, client):
        assert fetch_relay_info(url)["limitation"]["auth_required"] is True
        note = make_event(MEMBER)
        assert is_auth_required((await client.publish(note)).message)
        for request in (
            client.req("s", {}),
            client.count("s", {}),
            client.neg_open("s", {}, b"\x61"),
        ):
            assert is_auth_required(await reason_of_refusal(request))
        assert (await client.authenticate(MEMBER, url)).accepted
        assert (await client.publish(note)).accepted
        assert await client.req("s", {}) == [note]
        assert (await client.count("s", {}))["count"] == 1
        assert await client.neg_open("s", {}, b"\x61") == b"\x61"


async def test_authenticated_key_outside_the_allow_list_is_restricted():
    options = ("--auth-required", "--allow-pubkey", MEMBER.pubkey)
    async with connected(*options) as (url, client):
        assert (await client.authenticate(STRANGER, url)).accepted
        assert is_restricted(await reason_of_refusal(client.req("s", {})))
        assert is_restricted((await client.publish(make_event(STRANGER))).message)
        assert (await client.authenticate(MEMBER, url)).accepted
        assert await client.req("s", {}) == []


async def test_request_to_vanish_is_followed_without_auth():
    options = ("--auth-required", "--allow-pubkey", MEMBER.pubkey)
    async with connected(*options) as (url, client):
        note = make_event(MEMBER, created_at=int(time.time()) - 10)
        async with await RelayClient.open(url) as member:
            assert (await member.authenticate(MEMBER, url)).accepted
            assert (await member.publish(note)).accepted
            assert (await client.publish(make_vanish_request(MEMBER, ALL_RELAYS))).accepted
            assert await member.req("s", {"ids": [note["id"]]}) == []


async def test_guarded_kind_is_served_only_to_the_parties():
    options = ("--auth-read-kinds", "4,1059", "--auth-write-kinds", "1059")
    async with connected(*options) as (url, client):
        wrap = make_gift_wrap(MEMBER.pubkey)
        assert is_auth_required((await client.publish(wrap)).message)
        assert is_auth_required(await reason_of_refusal(client.req("s", {"kinds": [1, 1059]})))
        async with await RelayClient.open(url) as outsider:
            assert (await outsider.authenticate(STRANGER, url)).accepted
            assert await outsider.req("live", {"#p": [MEMBER.pubkey]}) == []
            assert (await client.authenticate(MEMBER, url)).accepted
            assert await client.req("live", {"#p": [MEMBER.pubkey]}) == []
            assert (await client.publish(wrap)).accepted
            assert await client.next_event("live") == wrap
            await outsider.expect_no_event("live")
            for filter_ in ({}, {"kinds": [1059]}, {"ids": [wrap["id"]]}):
                assert await client.req("s", filter_) == [wrap]
                assert await outsider.req("s", filter_) == []
                assert (await outsider.count("c", filter_))["count"] == 0


async def test_auth_event_must_name_one_of_the_relay_urls():
    async with connected("--relay-url", "wss://relay.example") as (url, client):
        for relay_url in (url, f"{url}/", "wss://relay.example/"):
            assert (await client.authenticate(MEMBER, relay_url)).accepted, relay_url
        for relay_url in ("wss://other.example", "https://relay.example", "relay.example"):
            ok = await client.authenticate(MEMBER, relay_url)
            assert (ok.accepted, ok.message) == (False, "invalid: relay does not match")


async def test_auth_event_expires_after_ten_minutes():
    async with connected() as (url, client):
        challenge = await client.wait_for_challenge()
        now = int(time.time())
        for created_at, accepted in ((now - 590, True), (now - 620, False), (now + 620, False)):
            event = make_auth_event(MEMBER, url, challenge, created_at)
            assert (await client.send_auth(event)).accepted is accepted, created_at - now


@pytest.mark.parametrize("frame_size", [SMALLEST_FRAME_SIZE_LIMIT, 60_000])
async def test_sync_with_small_frames(frame_size):
    rng = random.Random(77)
    events = [
        make_event(AUTHOR, content=str(number), created_at=1_700_000_000 + rng.randrange(40))
        for number in range(400)
    ]
    on_relay, on_client = events[:350], events[50:]
    async with connected("--sync-frame-size", str(frame_size)) as (_, client):
        for event in on_relay:
            assert (await client.publish(event)).accepted
        difference = await synchronize(
            client, "sync", {}, map(item_of, on_client), frame_size_limit=frame_size
        )
    assert difference.need == {event["id"] for event in events[:50]}
    assert difference.have == {event["id"] for event in events[350:]}


async def test_event_at_the_infinity_timestamp_is_left_out_of_sync():
    async with connected() as (_, client):
        assert (await client.publish(make_event(AUTHOR, created_at=2**64 - 1))).accepted
        assert (await synchronize(client, "sync", {}, [])).need == set()
