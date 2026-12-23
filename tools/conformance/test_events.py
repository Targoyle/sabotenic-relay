import hashlib

import pytest

from ..nostr import schnorr
from ..nostr.event import (
    compute_id,
    make_event,
    serialize,
    sign_fields_unchecked,
    sign_with_id,
)
from .helpers import (
    REASON_WITH_PREFIX,
    assert_connection_usable,
    assert_reason_prefix,
    ids_still_returned,
    is_refusal,
    open_relay,
    publish_accepted,
    query_once,
    recent_past_timestamp,
    reply_to_broken_event,
)

CONTROL_CHARACTERS = "a\x00b\x01c\x1fd\x7f"


@pytest.mark.nip("01", level="MUST")
async def test_valid_event_gets_ok(relay_url, key):
    event = make_event(key, content="hello")
    async with await open_relay(relay_url) as client:
        ok = await client.publish(event)
    assert ok.raw[:3] == ["OK", event["id"], True]
    assert isinstance(ok.raw[3], str)


@pytest.mark.nip("01", level="SHOULD")
async def test_stored_event_is_returned_unchanged(relay_url, key):
    event = make_event(
        key, content="本文", tags=[["t", "a", "extra"], ["x"]], created_at=recent_past_timestamp()
    )
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, event)
        assert await query_once(client, {"ids": [event["id"]]}) == [event]


@pytest.mark.nip("01", level="MUST")
@pytest.mark.parametrize(
    "content",
    [
        pytest.param("", id="empty"),
        pytest.param('a\nb"c\\d\re\tf\bg\fh', id="seven-escapes"),
        pytest.param("日本語 🌵 \u2028 \u2029 </script>", id="unicode"),
    ],
)
async def test_id_with_escaped_and_verbatim_characters(relay_url, key, content):
    event = make_event(key, content=content, tags=[["t", content]])
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, event)
        assert await query_once(client, {"ids": [event["id"]]}) == [event]


@pytest.mark.nip("01", level="MUST")
async def test_id_with_control_characters_is_verbatim(relay_url, key):
    event = make_event(key, content=CONTROL_CHARACTERS)
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, event)
        assert await query_once(client, {"ids": [event["id"]]}) == [event]


def _signed_over_other_form(key, content, *, escape_delete=False):
    created_at = recent_past_timestamp()
    tags = [["t", content]]
    preimage = serialize(key.pubkey, created_at, 1, tags, content, escape_other_controls=True)
    if escape_delete:
        preimage = preimage.replace(b"\x7f", b"\\u007f")
    fields = {"created_at": created_at, "kind": 1, "tags": tags, "content": content}
    return sign_with_id(hashlib.sha256(preimage).hexdigest(), {"pubkey": key.pubkey, **fields}, key)


@pytest.mark.nip("01")
@pytest.mark.unspecified
async def test_id_with_control_characters_escaped_is_accepted(relay_url, key):
    event = _signed_over_other_form(key, CONTROL_CHARACTERS)
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, event)
        assert await query_once(client, {"ids": [event["id"]]}) == [event]


@pytest.mark.nip("01")
@pytest.mark.unspecified
@pytest.mark.parametrize(
    "content", ["a\x7fb", "a\x01b\x7f"], ids=["delete-only", "with-other-control"]
)
async def test_id_with_delete_character_escaped_is_rejected(relay_url, key, content):
    event = _signed_over_other_form(key, content, escape_delete=True)
    async with await open_relay(relay_url) as client:
        ok = await client.publish(event)
        assert not ok.accepted
        assert_reason_prefix(ok)
        assert await query_once(client, {"ids": [event["id"]]}) == []


@pytest.mark.nip("01", level="DEFINITION")
@pytest.mark.parametrize(
    "kind",
    [
        1,
        pytest.param(40000, marks=pytest.mark.unspecified),
        pytest.param(65535, marks=pytest.mark.unspecified),
    ],
)
async def test_kind_range_is_accepted(relay_url, key, kind):
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, make_event(key, kind=kind))


def _wrong_id(key, _other):
    event = make_event(key, content="original")
    return {**event, "content": "changed"}


def _wrong_signature(key, _other):
    event = make_event(key)
    last = "0" if event["sig"][-1] != "0" else "1"
    return {**event, "sig": event["sig"][:-1] + last}


def _signature_of_other_key(key, other):
    event = make_event(key)
    signature = schnorr.sign(bytes.fromhex(event["id"]), other.secret)
    return {**event, "sig": signature.hex()}


def _pubkey_not_on_curve(key, _other):
    event = {**make_event(key), "pubkey": "f" * 64}
    return {**event, "id": compute_id(event)}


FORGERIES = [
    pytest.param(_wrong_id, id="id-mismatch"),
    pytest.param(_wrong_signature, id="bad-signature"),
    pytest.param(_signature_of_other_key, id="signature-of-other-key"),
    pytest.param(_pubkey_not_on_curve, id="pubkey-not-on-curve"),
]


@pytest.mark.nip("01", level="DEFINITION")
@pytest.mark.parametrize("forge", FORGERIES)
async def test_forged_event_is_rejected(relay_url, key, other_key, forge):
    event = forge(key, other_key)
    async with await open_relay(relay_url) as client:
        ok = await client.publish(event)
        assert not ok.accepted
        assert_reason_prefix(ok)
        assert await query_once(client, {"ids": [event["id"]]}) == []


@pytest.mark.nip("01")
@pytest.mark.unspecified
@pytest.mark.parametrize("forge", FORGERIES)
async def test_forged_event_reason_is_invalid(relay_url, key, other_key, forge):
    async with await open_relay(relay_url) as client:
        ok = await client.publish(forge(key, other_key))
    assert_reason_prefix(ok, "invalid")


@pytest.mark.nip("01")
@pytest.mark.unspecified
async def test_duplicate_event(relay_url, key):
    event = make_event(key)
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, event)
        ok = await client.publish(event)
        assert ok.accepted
        assert_reason_prefix(ok, "duplicate")
        assert await query_once(client, {"authors": [key.pubkey]}) == [event]


@pytest.mark.nip("01")
@pytest.mark.unspecified
async def test_stored_id_with_other_content_gets_ok_false(relay_url, key):
    event = make_event(key, content="original")
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, event)
        ok = await client.publish({**event, "content": "changed"})
        assert not ok.accepted, ok.message
        assert_reason_prefix(ok)
        assert await query_once(client, {"ids": [event["id"]]}) == [event]


@pytest.mark.nip("01")
@pytest.mark.unspecified
@pytest.mark.parametrize("field", ["id", "pubkey", "sig"])
async def test_uppercase_hex_is_rejected(relay_url, key, field):
    event = make_event(key)
    broken = {**event, field: event[field].upper()}
    if field == "pubkey":
        broken["id"] = compute_id(broken)
        broken["sig"] = schnorr.sign(bytes.fromhex(broken["id"]), key.secret).hex()
    async with await open_relay(relay_url) as client:
        await client.send(["EVENT", broken])
        reply = await reply_to_broken_event(client, broken["id"])
        assert is_refusal(reply, broken["id"]), reply
        await assert_connection_usable(client)


def _signed(key, **overrides):
    fields = {
        "created_at": recent_past_timestamp(),
        "kind": 1,
        "tags": [],
        "content": "",
        **overrides,
    }
    return sign_fields_unchecked(fields, key)


def _without(name):
    def build(key):
        event = make_event(key)
        del event[name]
        return event

    return build


def _replaced(name, value):
    return lambda key: {**make_event(key), name: value}


MALFORMED_WITH_READABLE_ID = [
    pytest.param(_without(name), id=f"no-{name}")
    for name in ("pubkey", "created_at", "kind", "tags", "content", "sig")
] + [
    pytest.param(lambda k: _signed(k, kind=65536), id="kind-65536"),
    pytest.param(lambda k: _signed(k, kind=-1), id="kind-negative"),
    pytest.param(lambda k: _signed(k, created_at=-1), id="created_at-negative"),
    pytest.param(_replaced("kind", "1"), id="kind-string"),
    pytest.param(_replaced("created_at", 1700000000.5), id="created_at-float"),
    pytest.param(_replaced("created_at", "1700000000"), id="created_at-string"),
    pytest.param(_replaced("content", 1), id="content-number"),
    pytest.param(_replaced("content", None), id="content-null"),
    pytest.param(_replaced("tags", {}), id="tags-object"),
    pytest.param(_replaced("tags", ["e"]), id="tag-not-array"),
    pytest.param(_replaced("tags", [["e", 1]]), id="tag-value-number"),
    pytest.param(_replaced("tags", [["e", None]]), id="tag-value-null"),
    pytest.param(_replaced("sig", "00"), id="sig-short"),
]

MALFORMED_WITHOUT_READABLE_ID = [
    pytest.param(_without("id"), id="no-id"),
    pytest.param(_replaced("id", "zz" * 32), id="id-not-hex"),
]


async def _assert_refused(relay_url, key, event):
    async with await open_relay(relay_url) as client:
        await client.send(["EVENT", event])
        reply = await reply_to_broken_event(client, event.get("id"))
        assert is_refusal(reply, event.get("id")), reply
        if reply[0] == "OK":
            assert REASON_WITH_PREFIX.fullmatch(reply[3]), reply
        await assert_connection_usable(client)
        assert await query_once(client, {"authors": [key.pubkey]}) == []


@pytest.mark.nip("01", level="MUST")
@pytest.mark.parametrize("build", MALFORMED_WITH_READABLE_ID)
async def test_broken_event_with_readable_id_gets_ok_false(relay_url, key, build):
    await _assert_refused(relay_url, key, build(key))


@pytest.mark.nip("01")
@pytest.mark.unspecified
@pytest.mark.parametrize("build", MALFORMED_WITHOUT_READABLE_ID)
async def test_broken_event_without_readable_id_is_refused(relay_url, key, build):
    await _assert_refused(relay_url, key, build(key))


@pytest.mark.nip("01")
@pytest.mark.unspecified
async def test_extra_fields_are_dropped(relay_url, key):
    event = make_event(key)
    async with await open_relay(relay_url) as client:
        ok = await client.publish({**event, "extra": "x"})
        assert ok.accepted, ok.message
        assert await query_once(client, {"ids": [event["id"]]}) == [event]


@pytest.mark.nip("01", level="MUST")
async def test_empty_tag_array_gets_a_reply(relay_url, key):
    event = make_event(key, tags=[[]])
    async with await open_relay(relay_url) as client:
        await client.publish(event)
        await assert_connection_usable(client)


@pytest.mark.nip("01")
@pytest.mark.unspecified
@pytest.mark.parametrize("tags", [[[]], [["t", "x"], []]])
async def test_empty_tag_array_is_rejected(relay_url, key, tags):
    async with await open_relay(relay_url) as client:
        ok = await client.publish(make_event(key, tags=tags))
        assert not ok.accepted
        assert REASON_WITH_PREFIX.fullmatch(ok.message), ok.message
        await assert_connection_usable(client)


@pytest.mark.nip("01", level="DEFINITION")
async def test_rejected_event_is_not_delivered(relay_url, key):
    good = make_event(key, content="good")
    forged = _wrong_id(key, None)
    async with await open_relay(relay_url) as client:
        assert await client.req("live", {"authors": [key.pubkey]}) == []
        assert not (await client.publish(forged)).accepted
        await publish_accepted(client, good)
        assert await client.next_event("live") == good
        await client.expect_no_event("live")
    async with await open_relay(relay_url) as client:
        assert await ids_still_returned(client, good, forged) == {good["id"]}
