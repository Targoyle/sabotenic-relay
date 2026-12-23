import asyncio
import time

import pytest

from ..nostr.event import make_event
from ..nostr.nip59 import KIND_GIFT_WRAP, make_gift_wrap
from ..nostr.nip62 import ALL_RELAYS, KIND_REQUEST_TO_VANISH, make_vanish_request
from .helpers import (
    authenticate_if_challenged,
    expect_recommended,
    ids,
    ids_still_returned,
    open_relay,
    publish_accepted,
    query_once,
    recent_past_timestamp,
    skip_unless_supported,
    unique_text,
)

ANOTHER_RELAY = "wss://another-relay.example"
REMOVAL_PATIENCE = 5.0
POLL_INTERVAL = 0.05


@pytest.fixture(autouse=True)
def _relay_supports_vanish(relay_url):
    skip_unless_supported(relay_url, 62)


def _note(key, offset=0, kind=1, tags=()):
    created_at = recent_past_timestamp() + offset
    return make_event(key, kind=kind, tags=tags, content=unique_text(), created_at=created_at)


def _vanish(key, *relays, offset=100):
    return make_vanish_request(key, *relays, created_at=recent_past_timestamp() + offset)


async def _remaining(client, filter_):
    deadline = time.monotonic() + REMOVAL_PATIENCE
    while True:
        events = await query_once(client, filter_)
        events = [event for event in events if event["kind"] != KIND_REQUEST_TO_VANISH]
        if not events or time.monotonic() > deadline:
            return events
        await asyncio.sleep(POLL_INTERVAL)


async def _publish_and_vanish(client, service_url, key, *events):
    await publish_accepted(client, *events)
    request = _vanish(key, service_url)
    reply = await client.publish(request)
    assert await _remaining(client, {"ids": ids(events)}) == [], reply.message
    return request


@pytest.mark.nip("62", level="MUST")
@pytest.mark.parametrize("target", ["this-relay", "one-of-several", "all-relays"])
async def test_vanish_removes_every_event_of_the_author(relay_url, service_url, key, target):
    relays = {
        "this-relay": [service_url],
        "one-of-several": [ANOTHER_RELAY, service_url],
        "all-relays": [ALL_RELAYS],
    }[target]
    unwanted = _note(key)
    events = [
        unwanted,
        _note(key, offset=1),
        _note(key, kind=0),
        _note(key, kind=10002),
        _note(key, kind=30023, tags=[["d", "a"]]),
        _note(key, offset=2, kind=5, tags=[["e", unwanted["id"]]]),
    ]
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, *events)
        assert await query_once(client, {"authors": [key.pubkey]}) != []
        reply = await client.publish(_vanish(key, *relays))
        assert await _remaining(client, {"authors": [key.pubkey]}) == [], reply.message


@pytest.mark.nip("62", level="MUST")
async def test_removed_events_cannot_come_back(relay_url, service_url, key, other_key):
    note, unwanted = _note(key), _note(key, offset=1)
    deletion = _note(key, offset=2, kind=5, tags=[["e", unwanted["id"]]])
    profile = _note(key, kind=0)
    everyone = {"authors": [key.pubkey, other_key.pubkey]}
    async with await open_relay(relay_url) as client, await open_relay(relay_url) as watcher:
        await publish_accepted(client, unwanted)
        await _publish_and_vanish(client, service_url, key, note, deletion, profile)
        await watcher.req("live", everyone)
        for event in (note, unwanted, deletion, profile):
            await client.publish(event)
        assert await ids_still_returned(client, note, unwanted, deletion, profile) == set()
        witness = _note(other_key)
        await publish_accepted(client, witness)
        assert await watcher.next_event("live") == witness


@pytest.mark.nip("62", level="DEFINITION")
async def test_events_newer_than_the_request_are_kept(relay_url, service_url, key):
    old, new = _note(key), _note(key, offset=200)
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, new)
        await _publish_and_vanish(client, service_url, key, old)
        assert await ids_still_returned(client, old, new) == {new["id"]}


@pytest.mark.nip("62", level="DEFINITION")
async def test_events_of_other_authors_are_kept(relay_url, service_url, key, other_key):
    mine = _note(key)
    about_me = _note(other_key, tags=[["p", key.pubkey], ["e", mine["id"]]])
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, about_me)
        await _publish_and_vanish(client, service_url, key, mine)
        assert await ids_still_returned(client, mine, about_me) == {about_me["id"]}


@pytest.mark.nip("62", level="DEFINITION")
@pytest.mark.parametrize("relays", [[ANOTHER_RELAY], ["all_relays"], []])
async def test_request_that_does_not_name_this_relay_removes_nothing(relay_url, key, relays):
    note = _note(key)
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, note)
        await client.publish(_vanish(key, *relays))
        assert await ids_still_returned(client, note) == {note["id"]}


@pytest.mark.nip("62", level="DEFINITION")
async def test_deleting_the_request_does_not_undo_it(relay_url, service_url, key):
    note = _note(key)
    async with await open_relay(relay_url) as client:
        request = await _publish_and_vanish(client, service_url, key, note)
        await client.publish(_note(key, offset=300, kind=5, tags=[["e", request["id"]]]))
        await client.publish(note)
        assert await ids_still_returned(client, note) == set()


@pytest.mark.nip("59", "62", level="SHOULD")
async def test_gift_wraps_for_the_author_are_removed(relay_url, service_url, key, other_key):
    to_author, to_other = (
        make_gift_wrap(recipient.pubkey, recent_past_timestamp()) for recipient in (key, other_key)
    )
    addressed = {"kinds": [KIND_GIFT_WRAP], "#p": [key.pubkey]}
    async with await open_relay(relay_url) as client:
        for reader in (key, other_key):
            await authenticate_if_challenged(client, service_url, reader)
        for wrap in (to_author, to_other):
            ok = await client.publish(wrap)
            if not ok.accepted:
                pytest.skip(f"対象リレーは gift wrap を受け付けない: {ok.message}")
        assert await query_once(client, addressed) == [to_author]
        await client.publish(_vanish(key, service_url))
        expect_recommended(
            await _remaining(client, addressed) == [], "公開鍵を宛先とする gift wrap を削除する"
        )
        assert await ids_still_returned(client, to_other) == {to_other["id"]}
