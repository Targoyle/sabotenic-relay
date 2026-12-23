import asyncio
import time

import pytest

from ..nostr.client import Closed, is_for
from ..nostr.event import make_event
from .helpers import (
    REASON_WITH_PREFIX,
    assert_connection_usable,
    ids,
    open_relay,
    publish_accepted,
    query_once,
    recent_past_timestamp,
    skip_unless_supported,
    unique_text,
)

INDEXING_PATIENCE = 5.0
POLL_INTERVAL = 0.05


@pytest.fixture(autouse=True)
def _relay_supports_search(relay_url):
    skip_unless_supported(relay_url, 50)


def _note(key, content, offset=0, kind=1, tags=()):
    created_at = recent_past_timestamp() + offset
    return make_event(key, kind=kind, tags=tags, content=content, created_at=created_at)


async def _wait_until_indexed(client, *events):
    deadline = time.monotonic() + INDEXING_PATIENCE
    for event in events:
        condition = {"search": event["content"], "ids": [event["id"]]}
        while ids(await query_once(client, condition)) != [event["id"]]:
            assert time.monotonic() < deadline, f"検索結果に見つからない: {event}"
            await asyncio.sleep(POLL_INTERVAL)


async def _publish_and_wait(client, *events):
    await publish_accepted(client, *events)
    await _wait_until_indexed(client, *events)


async def _found(client, search, **conditions):
    return ids(await query_once(client, {"search": search, **conditions}))


@pytest.mark.nip("50", level="SHOULD")
async def test_search_matches_content(relay_url, key):
    word = unique_text()
    hit = _note(key, f"cactus {word} flower")
    miss = _note(key, f"cactus {unique_text()} flower")
    async with await open_relay(relay_url) as client:
        await _publish_and_wait(client, hit, miss)
        assert await _found(client, word) == [hit["id"]]


@pytest.mark.nip("50", level="DEFINITION")
async def test_search_combines_with_other_conditions(relay_url, key, other_key):
    word = unique_text()
    mine = _note(key, f"mine {word}", tags=[["t", word]])
    newer = _note(key, f"newer {word}", offset=10)
    theirs = _note(other_key, f"theirs {word}")
    async with await open_relay(relay_url) as client:
        await _publish_and_wait(client, mine, newer, theirs)
        assert set(await _found(client, word, authors=[key.pubkey])) == {mine["id"], newer["id"]}
        assert await _found(client, word, **{"#t": [word]}) == [mine["id"]]
        assert await _found(client, word, since=newer["created_at"]) == [newer["id"]]
        assert await _found(client, word, ids=[theirs["id"]]) == [theirs["id"]]
        assert await _found(client, word, kinds=[7]) == []


@pytest.mark.nip("50", level="SHOULD")
async def test_unsupported_extension_is_ignored(relay_url, key):
    word = unique_text()
    event = _note(key, f"cactus {word}")
    async with await open_relay(relay_url) as client:
        await _publish_and_wait(client, event)
        assert await _found(client, f"{word} sabotenic-unknown:value") == [event["id"]]


@pytest.mark.nip("50")
@pytest.mark.unspecified
async def test_all_words_are_required_as_substrings(relay_url, key):
    first, second = unique_text(), unique_text()
    both = _note(key, f"{second}と{first}")
    only_first = _note(key, first)
    async with await open_relay(relay_url) as client:
        await _publish_and_wait(client, both, only_first)
        assert await _found(client, f"{first} {second}") == [both["id"]]
        assert await _found(client, f"{first}\u3000{second[2:9]}") == [both["id"]]


@pytest.mark.nip("50")
@pytest.mark.unspecified
async def test_width_case_and_combining_marks_are_folded(relay_url, key):
    word = unique_text()
    contents = [f"ﾊﾞｰｶﾞｰ {word}", f"ハ\u3099ーカ\u3099ー {word}", f"バーガー {word.upper()}"]
    events = [_note(key, content) for content in contents]
    async with await open_relay(relay_url) as client:
        await _publish_and_wait(client, *events)
        for text in contents:
            assert set(await _found(client, text)) == set(ids(events)), text


@pytest.mark.nip("50")
@pytest.mark.unspecified
async def test_limit_keeps_last_stored_first(relay_url, key):
    word = unique_text()
    events = [_note(key, f"{word} {n}", offset=-n) for n in range(4)]
    async with await open_relay(relay_url) as client:
        await _publish_and_wait(client, *events)
        newest_first = ids(events)[::-1]
        assert await _found(client, word) == newest_first
        assert await _found(client, word, limit=2) == newest_first[:2]


@pytest.mark.nip("50")
@pytest.mark.unspecified
async def test_search_does_not_deliver_new_events(relay_url, key):
    word = unique_text()
    async with await open_relay(relay_url) as client:
        assert await client.req("searching", {"search": word}) == []
        assert await client.req("mixed", {"search": word}, {"authors": [key.pubkey]}) == []
        event = _note(key, word)
        await publish_accepted(client, event)
        assert await client.next_event("mixed") == event
        await client.expect_no_event("searching")


@pytest.mark.nip("01", "50", level="MUST")
async def test_search_with_limit_zero_is_closed_or_delivers_new_events(relay_url, key):
    word = unique_text()
    async with await open_relay(relay_url) as client:
        await client.send(["REQ", "new", {"search": word, "limit": 0}])
        reply = await client.recv(lambda m: is_for(m, "new", "EVENT", "EOSE", "CLOSED"))
        if reply[0] == "CLOSED":
            assert REASON_WITH_PREFIX.fullmatch(reply[2]), reply
            return
        assert reply[0] == "EOSE", reply
        event = _note(key, word)
        await publish_accepted(client, event)
        assert await client.next_event("new") == event


@pytest.mark.nip("09", "50")
@pytest.mark.unspecified
async def test_deleted_event_is_not_found(relay_url, key):
    word = unique_text()
    kept, deleted = _note(key, f"kept {word}"), _note(key, f"deleted {word}")
    async with await open_relay(relay_url) as client:
        await _publish_and_wait(client, kept, deleted)
        await publish_accepted(client, make_event(key, kind=5, tags=[["e", deleted["id"]]]))
        assert await _found(client, word) == [kept["id"]]


@pytest.mark.nip("50")
@pytest.mark.unspecified
async def test_search_without_words_applies_other_conditions(relay_url, key):
    event = _note(key, unique_text())
    async with await open_relay(relay_url) as client:
        await _publish_and_wait(client, event)
        for text in ("", " \u3000", "sabotenic-unknown:value"):
            assert await _found(client, text, authors=[key.pubkey]) == [event["id"]], text


@pytest.mark.nip("45", "50")
@pytest.mark.unspecified
async def test_count_with_search_is_closed(relay_url):
    async with await open_relay(relay_url) as client:
        with pytest.raises(Closed):
            await client.count("counted", {"search": "cactus"})
        await assert_connection_usable(client)


@pytest.mark.nip("50")
@pytest.mark.unspecified
@pytest.mark.parametrize("search", [1, None, ["cactus"], "x" * 100_000])
async def test_bad_search_is_closed(relay_url, search):
    async with await open_relay(relay_url) as client:
        await client.send(["REQ", "bad", {"search": search}])
        reply = await client.recv(lambda m: is_for(m, "bad", "EVENT", "EOSE", "CLOSED"))
        assert reply[0] == "CLOSED", reply
        await assert_connection_usable(client)
