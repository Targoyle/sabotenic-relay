import random

import pytest

from ..nostr.client import SyncRefused, is_for
from ..nostr.event import make_event
from ..nostr.negentropy import SMALLEST_FRAME_SIZE_LIMIT, NegentropyClient, item_of
from ..nostr.nip77 import synchronize
from .helpers import (
    REASON_WITH_PREFIX,
    assert_connection_usable,
    expect_recommended,
    ids,
    open_relay,
    publish_accepted,
    publish_in_batches,
    recent_past_timestamp,
    skip_unless_supported,
    unique_text,
)

UNKNOWN_VERSION = 0x7F


@pytest.fixture(autouse=True)
def _relay_supports_sync(relay_url):
    skip_unless_supported(relay_url, 77)


def _notes(key, count, distinct_timestamps=400, kind=1, tags=()):
    start = recent_past_timestamp()
    rng = random.Random(f"{count}/{distinct_timestamps}")
    return [
        make_event(
            key,
            kind=kind,
            tags=tags,
            content=str(number),
            created_at=start + rng.randrange(distinct_timestamps),
        )
        for number in range(count)
    ]


async def _synchronize(client, filter_, local_events, **options):
    items = [item_of(event) for event in local_events]
    return await synchronize(client, f"n-{unique_text()}", filter_, items, **options)


async def _assert_difference(client, filter_, local_events, relay_events, **options):
    got = await _synchronize(client, filter_, local_events, **options)
    local, remote = set(ids(local_events)), set(ids(relay_events))
    assert (got.have, got.need) == (local - remote, remote - local)


@pytest.mark.nip("77", level="DEFINITION")
@pytest.mark.parametrize("distinct_timestamps", [1, 400])
@pytest.mark.parametrize(
    ("shared", "only_local", "only_relay"),
    [(0, 0, 0), (5, 0, 0), (0, 0, 40), (0, 40, 0), (60, 10, 10), (300, 3, 3)],
)
async def test_differences_are_found(
    relay_url, key, distinct_timestamps, shared, only_local, only_relay
):
    events = _notes(key, shared + only_local + only_relay, distinct_timestamps)
    on_relay = events[: shared + only_relay]
    local = events[:shared] + events[shared + only_relay :]
    async with await open_relay(relay_url) as client:
        await publish_in_batches(client, on_relay)
        await _assert_difference(client, {"authors": [key.pubkey]}, local, on_relay)


@pytest.mark.nip("77", level="DEFINITION")
@pytest.mark.parametrize("frame_size_limit", [SMALLEST_FRAME_SIZE_LIMIT, 4096])
async def test_client_may_limit_its_message_size(relay_url, key, frame_size_limit):
    events = _notes(key, 200)
    async with await open_relay(relay_url) as client:
        await publish_in_batches(client, events[:150])
        await _assert_difference(
            client,
            {"authors": [key.pubkey]},
            events[50:],
            events[:150],
            frame_size_limit=frame_size_limit,
        )


@pytest.mark.nip("01", "77", level="DEFINITION")
async def test_filter_selects_the_events_to_compare(relay_url, key, other_key):
    word = unique_text()
    tagged = _notes(key, 3, tags=[["t", word]])
    others = [*_notes(key, 3, kind=6), *_notes(other_key, 3)]
    latest = max(event["created_at"] for event in tagged)
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, *tagged, *others)
        for filter_, expected in [
            ({"#t": [word]}, tagged),
            ({"authors": [key.pubkey], "kinds": [6]}, others[:3]),
            ({"authors": [key.pubkey, other_key.pubkey]}, tagged + others),
            (
                {"#t": [word], "since": latest},
                [event for event in tagged if event["created_at"] >= latest],
            ),
            (
                {"#t": [word], "until": latest - 1},
                [event for event in tagged if event["created_at"] < latest],
            ),
            ({"ids": [others[-1]["id"]]}, others[-1:]),
        ]:
            await _assert_difference(client, filter_, [], expected)


@pytest.mark.nip("77", level="DEFINITION")
async def test_syncs_on_one_connection_are_independent(relay_url, key, other_key):
    mine, theirs = _notes(key, 50), _notes(other_key, 50)
    async with await open_relay(relay_url) as client:
        await publish_in_batches(client, mine + theirs)
        syncs = {
            "first": (key, mine, NegentropyClient(map(item_of, mine[:45]))),
            "second": (other_key, theirs, NegentropyClient(map(item_of, theirs[5:]))),
        }
        replies = {
            name: await client.neg_open(name, {"authors": [author.pubkey]}, local.initiate())
            for name, (author, _, local) in syncs.items()
        }
        while replies:
            for name, reply in list(replies.items()):
                message = syncs[name][2].reconcile(reply)
                if message is None:
                    del replies[name]
                else:
                    replies[name] = await client.neg_msg(name, message)
    assert {id_.hex() for id_ in syncs["first"][2].need} == set(ids(mine[45:]))
    assert {id_.hex() for id_ in syncs["second"][2].need} == set(ids(theirs[:5]))
    assert not syncs["first"][2].have and not syncs["second"][2].have


@pytest.mark.nip("77", level="DEFINITION")
async def test_opening_an_open_id_again_replaces_the_sync(relay_url, key, other_key):
    mine, theirs = _notes(key, 3), _notes(other_key, 3)
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, *mine, *theirs)
        initial = NegentropyClient([]).initiate()
        await client.neg_open("same", {"authors": [key.pubkey]}, initial)
        got = await synchronize(client, "same", {"authors": [other_key.pubkey]}, [])
        assert got.need == set(ids(theirs))


@pytest.mark.nip("77", level="DEFINITION")
async def test_sync_ids_and_subscription_ids_are_separate(relay_url, key):
    mine = {"authors": [key.pubkey]}
    initial = NegentropyClient([]).initiate()
    async with await open_relay(relay_url) as client:
        assert await client.req("same", mine) == []
        await client.neg_open("same", mine, initial)
        await client.neg_close("same")
        first = _notes(key, 1)[0]
        await publish_accepted(client, first)
        assert await client.next_event("same") == first
        await client.neg_open("same", mine, initial)
        await client.close_subscription("same")
        await client.neg_msg("same", initial)


@pytest.mark.nip("77", level="SHOULD")
async def test_unknown_protocol_version_gets_the_supported_version(relay_url, key):
    mine = {"authors": [key.pubkey]}
    async with await open_relay(relay_url) as client:
        try:
            reply = await client.neg_open("version", mine, bytes([UNKNOWN_VERSION]))
        except SyncRefused as refused:
            reply = refused.reason.encode()
        expect_recommended(
            len(reply) == 1 and reply != bytes([UNKNOWN_VERSION]),
            "対応する最も高いバージョンを 1 バイトで返す",
        )
        await _assert_difference(client, mine, [], [])


@pytest.mark.nip("77")
@pytest.mark.unspecified
@pytest.mark.parametrize(
    ("filter_", "message"),
    [
        ({}, "zz"),
        ({}, "616"),
        ({}, "6101"),
        ({}, "61000003"),
        ({}, "6100000281ffffffffffffffff7f"),
        ({"kinds": "x"}, "61"),
    ],
    ids=[
        "not-hex",
        "odd-length",
        "truncated-bound",
        "unknown-mode",
        "huge-id-list",
        "bad-filter",
    ],
)
async def test_connection_survives_a_malformed_sync(relay_url, key, filter_, message):
    conditions = {"authors": [key.pubkey], **filter_}
    async with await open_relay(relay_url) as client:
        await client.send(["NEG-OPEN", "bad", conditions, message])
        reply = await client.recv(lambda m: is_for(m, "bad", "NEG-ERR") or m[0] == "NOTICE")
        if reply[0] == "NEG-ERR":
            assert REASON_WITH_PREFIX.fullmatch(reply[2])
        await assert_connection_usable(client)
        await _assert_difference(client, {"authors": [key.pubkey]}, [], [])
