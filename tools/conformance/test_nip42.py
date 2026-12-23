import contextlib

import pytest

from ..nostr.client import Closed
from ..nostr.event import make_event
from ..nostr.nip11 import fetch_relay_info
from ..nostr.nip42 import AUTH_REQUIRED, KIND_CLIENT_AUTH, make_auth_event, reason_prefix
from ..nostr.nip59 import KIND_GIFT_WRAP, make_gift_wrap
from .helpers import (
    CHALLENGE_PATIENCE,
    assert_reason_prefix,
    ids,
    now,
    open_relay,
    publish_accepted,
    query_once,
    skip_unless_supported,
    unique_text,
)

ONE_DAY = 24 * 60 * 60
SERVED = ""


@pytest.fixture(autouse=True)
def _relay_supports_auth(relay_url):
    skip_unless_supported(relay_url, 42)


def _gift_wraps_for(key):
    return {"kinds": [KIND_GIFT_WRAP], "#p": [key.pubkey]}


def _protected_event(key):
    return make_event(key, content=unique_text(), tags=[["-"]])


async def _challenge(client, key):
    with contextlib.suppress(TimeoutError):
        return await client.wait_for_challenge(CHALLENGE_PATIENCE)
    await client.send(["REQ", "provoke", _gift_wraps_for(key)])
    await client.send(["EVENT", _protected_event(key)])
    await client.close_subscription("provoke")
    with contextlib.suppress(TimeoutError):
        return await client.wait_for_challenge(CHALLENGE_PATIENCE)
    pytest.skip("対象リレーが challenge を送らない")


@contextlib.asynccontextmanager
async def _authenticated(relay_url, service_url, *keys):
    async with await open_relay(relay_url) as client:
        for key in keys:
            await _challenge(client, key)
            assert (await client.authenticate(key, service_url)).accepted
        yield client


async def _query_gift_wraps(client, key):
    try:
        events = await query_once(client, _gift_wraps_for(key))
    except Closed as closed:
        return reason_prefix(closed.message), []
    return SERVED, sorted(ids(events))


async def _count_gift_wraps(client, key):
    try:
        result = await client.count(f"c-{unique_text()}", _gift_wraps_for(key))
    except Closed as closed:
        return reason_prefix(closed.message), 0
    return SERVED, result["count"]


async def _publish_gift_wrap(client, key):
    ok = await client.publish(make_gift_wrap(key.pubkey))
    return (SERVED if ok.accepted else reason_prefix(ok.message)), None


async def _publish_protected_event(client, key):
    ok = await client.publish(_protected_event(key))
    return (SERVED if ok.accepted else reason_prefix(ok.message)), None


REQUESTS = {
    "query-gift-wraps": _query_gift_wraps,
    "count-gift-wraps": _count_gift_wraps,
    "publish-gift-wrap": _publish_gift_wrap,
    "publish-protected-event": _publish_protected_event,
}


def _skip_if_request_is_not_supported(relay_url, name):
    if name == "count-gift-wraps":
        skip_unless_supported(relay_url, 45)


@pytest.mark.nip("11", "42", level="MUST")
async def test_challenge_comes_first_when_auth_is_required(relay_url):
    if not fetch_relay_info(relay_url).get("limitation", {}).get("auth_required"):
        pytest.skip("対象リレーは auth_required を公表していない")
    async with await open_relay(relay_url) as client:
        assert await client.wait_for_challenge()


@pytest.mark.nip("42", level="DEFINITION")
async def test_valid_auth_is_accepted(relay_url, service_url, key):
    async with await open_relay(relay_url) as client:
        event = make_auth_event(key, service_url, await _challenge(client, key))
        ok = await client.send_auth(event)
        assert ok.accepted, ok.message


def _broken_auth_event(defect, key, other_key, service_url, challenge):
    valid = make_auth_event(key, service_url, challenge)
    relay_tag, challenge_tag = valid["tags"]
    match defect:
        case "other-kind":
            return make_event(key, kind=1, tags=valid["tags"])
        case "old":
            return make_auth_event(key, service_url, challenge, now() - ONE_DAY)
        case "future":
            return make_auth_event(key, service_url, challenge, now() + ONE_DAY)
        case "other-challenge":
            return make_auth_event(key, service_url, unique_text())
        case "no-challenge":
            return make_event(key, kind=KIND_CLIENT_AUTH, tags=[relay_tag])
        case "other-relay":
            return make_auth_event(key, "wss://another-relay.example/", challenge)
        case "no-relay":
            return make_event(key, kind=KIND_CLIENT_AUTH, tags=[challenge_tag])
        case "signed-by-another-key":
            signature = make_auth_event(other_key, service_url, challenge)["sig"]
            return {**valid, "sig": signature}
    raise ValueError(defect)


@pytest.mark.nip("42", level="MUST")
@pytest.mark.parametrize(
    "defect",
    [
        "other-kind",
        "old",
        "future",
        "other-challenge",
        "no-challenge",
        "other-relay",
        "no-relay",
        "signed-by-another-key",
    ],
)
async def test_invalid_auth_gets_ok_false_and_changes_nothing(
    relay_url, service_url, key, other_key, defect
):
    async with await open_relay(relay_url) as client:
        challenge = await _challenge(client, key)
        before = await _query_gift_wraps(client, key)
        event = _broken_auth_event(defect, key, other_key, service_url, challenge)
        ok = await client.send_auth(event)
        assert not ok.accepted
        assert_reason_prefix(ok)
        assert await _query_gift_wraps(client, key) == before


@pytest.mark.nip("42", level="DEFINITION")
@pytest.mark.parametrize("name", REQUESTS)
async def test_auth_required_is_not_answered_after_auth(relay_url, service_url, key, name):
    _skip_if_request_is_not_supported(relay_url, name)
    request = REQUESTS[name]
    async with await open_relay(relay_url) as client:
        reason, _ = await request(client, key)
        if reason != AUTH_REQUIRED:
            pytest.skip("対象リレーはこの要求に認証を求めない")
        await _challenge(client, key)
        assert (await client.authenticate(key, service_url)).accepted
        for _ in range(2):
            reason, _ = await request(client, key)
            assert reason != AUTH_REQUIRED


@pytest.mark.nip("42", level="MUST")
@pytest.mark.parametrize("name", REQUESTS)
async def test_all_authenticated_pubkeys_count(relay_url, service_url, key, other_key, name):
    _skip_if_request_is_not_supported(relay_url, name)
    request = REQUESTS[name]
    async with _authenticated(relay_url, service_url, key, other_key) as both:
        for recipient in (key, other_key):
            await both.publish(make_gift_wrap(recipient.pubkey))
        for asking in (key, other_key):
            async with await open_relay(relay_url) as nobody:
                without_auth = await request(nobody, asking)
            async with _authenticated(relay_url, service_url, asking) as alone:
                expected = await request(alone, asking)
            assert await request(both, asking) == expected
            if without_auth == expected:
                pytest.skip("対象リレーではこの要求の結果が認証で変わらない")


@pytest.mark.nip("42", level="MUST")
async def test_auth_event_is_never_sent_to_clients(relay_url, service_url, key, other_key):
    mine = {"authors": [key.pubkey]}
    async with (
        _authenticated(relay_url, service_url, other_key) as watcher,
        _authenticated(relay_url, service_url, key) as author,
    ):
        for client in (watcher, author):
            assert await client.req("all", mine) == []
            assert await client.req("auth", {**mine, "kinds": [KIND_CLIENT_AUTH]}) == []
        auth_event = make_auth_event(key, service_url, author.challenge)
        assert (await author.send_auth(auth_event)).accepted
        await author.publish(auth_event)
        witness = make_event(key, content=unique_text())
        await publish_accepted(author, witness)
        for client in (watcher, author):
            assert await client.next_event("all") == witness
            await client.expect_no_event("auth")
            assert await query_once(client, {"ids": [auth_event["id"]]}) == []
