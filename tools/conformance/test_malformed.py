import pytest
from websockets.exceptions import ConnectionClosed, InvalidHandshake

from ..nostr.client import is_for
from ..nostr.event import make_event, to_json
from ..nostr.nip11 import fetch_relay_info
from .helpers import (
    REASON_WITH_PREFIX,
    assert_connection_usable,
    is_refusal,
    open_relay,
    publish_accepted,
    query_once,
    recent_past_timestamp,
    reply_to_broken_event,
    unique_text,
)

GARBAGE = {
    "empty": "",
    "not-json": "this is not json",
    "truncated": '["REQ","a",{',
    "object": '{"a":1}',
    "string": '"REQ"',
    "number": "123",
    "null": "null",
    "empty-array": "[]",
    "number-first": "[1,2]",
    "unknown-type": '["SABOTENIC-UNKNOWN"]',
    "lowercase-type": '["req","a",{}]',
    "event-without-object": '["EVENT"]',
    "event-string": '["EVENT","x"]',
    "event-empty-object": '["EVENT",{}]',
    "req-without-id": '["REQ"]',
    "req-number-id": '["REQ",1,{}]',
    "close-without-id": '["CLOSE"]',
    "close-number-id": '["CLOSE",1]',
    "count-without-id": '["COUNT"]',
    "nan": '["REQ","a",{"limit":NaN}]',
    "deeply-nested": "[" * 50_000 + "]" * 50_000,
    "lone-surrogate": '["REQ","\\ud800",{"ids":[]}]',
    "binary": b"\x00\x01\x02\xff",
}


@pytest.mark.nip("01")
@pytest.mark.unspecified
@pytest.mark.parametrize("data", GARBAGE.values(), ids=GARBAGE.keys())
async def test_connection_survives_garbage(relay_url, key, data):
    async with await open_relay(relay_url) as client:
        await client.send_raw(data)
        await assert_connection_usable(client)
        await publish_accepted(client, make_event(key, content=unique_text()))


@pytest.mark.nip("01")
@pytest.mark.unspecified
@pytest.mark.parametrize("name", ["not-json", "object", "empty-array", "unknown-type"])
async def test_garbage_gets_notice(relay_url, name):
    async with await open_relay(relay_url) as client:
        await client.send_raw(GARBAGE[name])
        message = await client.recv()
    assert message[0] == "NOTICE"
    assert isinstance(message[1], str)


@pytest.mark.nip("01")
@pytest.mark.unspecified
async def test_truncated_req_gets_notice_or_closed(relay_url):
    async with await open_relay(relay_url) as client:
        await client.send_raw(GARBAGE["truncated"])
        message = await client.recv()
    assert message[0] == "NOTICE" or message[:2] == ["CLOSED", "a"], message
    assert isinstance(message[-1], str)


@pytest.mark.nip("01")
@pytest.mark.unspecified
async def test_lone_surrogate_content_is_not_accepted(relay_url, key):
    event = make_event(key, content="SURROGATE")
    raw = to_json(["EVENT", event]).replace('"SURROGATE"', '"\\ud800"')
    async with await open_relay(relay_url) as client:
        await client.send_raw(raw)
        reply = await reply_to_broken_event(client, event["id"])
        assert is_refusal(reply, event["id"]), reply
        await assert_connection_usable(client)
        assert await query_once(client, {"authors": [key.pubkey]}) == []


@pytest.mark.nip("01", level="DEFINITION")
@pytest.mark.parametrize(
    "subscription_id",
    ["a", "x" * 64, 'with space "quote" \\ 日本語'],
    ids=["one-char", "64-chars", "arbitrary"],
)
async def test_valid_subscription_ids(relay_url, key, subscription_id):
    event = make_event(key, content=unique_text(), created_at=recent_past_timestamp())
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, event)
        assert await client.req(subscription_id, {"authors": [key.pubkey]}) == [event]


def _too_long(relay_url):
    try:
        advertised = fetch_relay_info(relay_url).get("limitation", {}).get("max_subid_length", 64)
    except (RuntimeError, OSError, ValueError):
        advertised = 64
    return "x" * (max(64, advertised) + 1)


def _invalid_subscription_id(relay_url, length):
    return "" if length == "empty" else _too_long(relay_url)


@pytest.mark.nip("01", "45", level="MUST")
@pytest.mark.parametrize("verb", ["REQ", "COUNT"])
@pytest.mark.parametrize("length", ["empty", "too-long"])
async def test_invalid_subscription_id_gets_eose_or_closed(relay_url, key, verb, length):
    subscription_id = _invalid_subscription_id(relay_url, length)
    final = "EOSE" if verb == "REQ" else "COUNT"
    async with await open_relay(relay_url) as client:
        await client.send([verb, subscription_id, {"authors": [key.pubkey]}])
        await client.recv(lambda m: is_for(m, subscription_id, final, "CLOSED"))
        await assert_connection_usable(client)


@pytest.mark.nip("01")
@pytest.mark.unspecified
@pytest.mark.parametrize("length", ["empty", "too-long"])
async def test_invalid_subscription_id_is_refused(relay_url, key, length):
    subscription_id = _invalid_subscription_id(relay_url, length)
    async with await open_relay(relay_url) as client:
        await client.send(["REQ", subscription_id, {"authors": [key.pubkey]}])
        reply = await client.recv(lambda m: is_for(m, subscription_id, "EOSE", "CLOSED"))
        assert reply[0] == "CLOSED", reply
        await assert_connection_usable(client)


BAD_FILTERS = {
    "not-object": "x",
    "array": [],
    "ids-not-array": {"ids": "0" * 64},
    "ids-number": {"ids": [1]},
    "ids-short": {"ids": ["abc"]},
    "authors-not-array": {"authors": "0" * 64},
    "authors-short": {"authors": ["abc"]},
    "kinds-not-array": {"kinds": 1},
    "kinds-string": {"kinds": ["1"]},
    "kinds-negative": {"kinds": [-1]},
    "kinds-too-large": {"kinds": [65536]},
    "since-string": {"since": "1"},
    "until-negative": {"until": -1},
    "limit-negative": {"limit": -1},
    "limit-string": {"limit": "10"},
    "limit-float": {"limit": 1.5},
    "tag-not-array": {"#t": "x"},
    "tag-number": {"#t": [1]},
    "e-tag-short": {"#e": ["abc"]},
    "p-tag-short": {"#p": ["abc"]},
}


@pytest.mark.nip("01", "45", level="MUST")
@pytest.mark.parametrize("verb", ["REQ", "COUNT"])
@pytest.mark.parametrize("bad", BAD_FILTERS.values(), ids=BAD_FILTERS.keys())
async def test_bad_filter_gets_eose_or_closed(relay_url, key, verb, bad):
    query_id = f"bad-{unique_text()}"
    if isinstance(bad, dict):
        bad = {"authors": [key.pubkey], **bad}
    async with await open_relay(relay_url) as client:
        await client.send([verb, query_id, bad])
        final = "EOSE" if verb == "REQ" else "COUNT"
        reply = await client.recv(lambda m: m[0] in (final, "CLOSED") and m[1] == query_id)
        if reply[0] == "CLOSED":
            assert REASON_WITH_PREFIX.fullmatch(reply[2]), reply
        await assert_connection_usable(client)


@pytest.mark.nip("01")
@pytest.mark.unspecified
@pytest.mark.parametrize("bad", BAD_FILTERS.values(), ids=BAD_FILTERS.keys())
async def test_bad_filter_is_refused(relay_url, key, bad):
    if isinstance(bad, dict):
        bad = {"authors": [key.pubkey], **bad}
    async with await open_relay(relay_url) as client:
        await client.req("witness", {"authors": [key.pubkey]})
        await client.send(["REQ", "bad", bad])
        reply = await client.recv(lambda m: m[0] in ("EOSE", "CLOSED") and m[1] == "bad")
        assert reply[0] == "CLOSED", reply
        event = make_event(key, content=unique_text())
        await publish_accepted(client, event)
        assert await client.next_event("witness") == event
        await client.expect_no_event("bad")


@pytest.mark.nip("01")
@pytest.mark.unspecified
async def test_refused_req_ends_previous_subscription(relay_url, key):
    async with await open_relay(relay_url) as client:
        await client.req("s", {"authors": [key.pubkey]})
        await client.req("witness", {"authors": [key.pubkey]})
        await client.send(["REQ", "s", {"kinds": "x"}])
        await client.recv(lambda m: m[0] == "CLOSED" and m[1] == "s")
        event = make_event(key, content=unique_text())
        await publish_accepted(client, event)
        assert await client.next_event("witness") == event
        await client.expect_no_event("s")


async def _reply_to(client, target, *types):
    try:
        return await client.recv(lambda m: is_for(m, target, *types))
    except TimeoutError:
        raise AssertionError(f"ID を付けた応答が返らない: {target}") from None


@pytest.mark.nip("01", "45", level="MUST")
async def test_burst_of_unreadable_messages_is_answered_with_their_ids(relay_url, key):
    awaited = []
    messages = []
    for number in range(60):
        event = make_event(key, content=str(number))
        event_without_signature = {name: event[name] for name in event if name != "sig"}
        messages += [
            ["REQ", f"req-{number}", {"authors": [key.pubkey], "limit": -1}],
            ["COUNT", f"count-{number}", {"authors": [key.pubkey], "limit": -1}],
            ["EVENT", event_without_signature],
        ]
        awaited += [
            (f"req-{number}", "EOSE", "CLOSED"),
            (f"count-{number}", "COUNT", "CLOSED"),
            (event["id"], "OK"),
        ]
    async with await open_relay(relay_url) as client:
        for message in messages:
            await client.send(message)
        for target, *types in awaited:
            reply = await _reply_to(client, target, *types)
            if reply[0] in ("OK", "CLOSED"):
                reason = reply[3] if reply[0] == "OK" else reply[2]
                assert REASON_WITH_PREFIX.fullmatch(reason), reply


UNKNOWN_ELEMENTS = {
    "unknown-key": {"sabotenic_unknown": True},
    "search": {"search": "x"},
    "long-tag-name": {"#title": ["x"]},
}


@pytest.mark.nip("01")
@pytest.mark.unspecified
@pytest.mark.parametrize("element", UNKNOWN_ELEMENTS.values(), ids=UNKNOWN_ELEMENTS.keys())
async def test_unknown_filter_element_is_refused(relay_url, key, element):
    if "search" in element and 50 in fetch_relay_info(relay_url).get("supported_nips", []):
        pytest.skip("対象リレーは検索に対応している")
    async with await open_relay(relay_url) as client:
        await client.send(["REQ", "u", {"authors": [key.pubkey], **element}])
        reply = await client.recv(lambda m: is_for(m, "u", "EOSE", "CLOSED"))
        assert reply[0] == "CLOSED", reply
        await assert_connection_usable(client)


@pytest.mark.nip("01")
@pytest.mark.unspecified
async def test_uppercase_hex_in_filter_is_refused(relay_url, key):
    async with await open_relay(relay_url) as client:
        event = make_event(key, content=unique_text())
        await publish_accepted(client, event)
        await client.send(["REQ", "u", {"ids": [event["id"].upper()]}])
        reply = await client.recv(lambda m: is_for(m, "u", "EVENT", "EOSE", "CLOSED"))
        assert reply[0] == "CLOSED", reply


@pytest.mark.nip("01")
@pytest.mark.unspecified
async def test_oversized_message_does_not_stop_relay(relay_url, key):
    limit = fetch_relay_info(relay_url).get("limitation", {}).get("max_message_length", 1 << 20)
    event = make_event(key, content="x" * (limit + 1))
    async with await open_relay(relay_url) as client:
        try:
            await client.send(["EVENT", event])
            reply = await client.recv()
        except ConnectionClosed:
            pass
        else:
            assert reply[0] == "NOTICE" or (reply[0] == "OK" and reply[2] is False), reply[:2]
    async with await open_relay(relay_url) as client:
        await assert_connection_usable(client)
        assert await query_once(client, {"authors": [key.pubkey]}) == []


@pytest.mark.nip("01", level="MUST")
async def test_other_path_is_not_accepted(relay_url):
    url = f"{relay_url.rstrip('/')}/sabotenic-{unique_text()}"
    with pytest.raises(InvalidHandshake):
        async with await open_relay(url):
            pass
