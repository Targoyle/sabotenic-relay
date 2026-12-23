import os
from typing import Any

import pytest

from ..nostr.event import Key, make_event
from ..nostr.nip11 import fetch_relay_info
from ..nostr.nip86 import decode_response, encode_request, post_management_request
from ..nostr.nip98 import KIND_HTTP_AUTH, encode_authorization, make_http_auth_event, payload_hash
from .helpers import (
    assert_reason_prefix,
    now,
    open_relay,
    publish_accepted,
    skip_unless_supported,
    unique_text,
)

ADMIN_SECRET = "RELAY_ADMIN_SECRET"
LIST_METHOD = "listbannedpubkeys"
UNUSUAL_KIND = 9321
DOCUMENTATION_ADDRESS = "192.0.2.123"


@pytest.fixture(autouse=True)
def _relay_has_management_api(relay_url):
    skip_unless_supported(relay_url, 86)


@pytest.fixture
def admin_key() -> Key:
    secret = os.environ.get(ADMIN_SECRET)
    if not secret:
        pytest.skip(f"管理者の秘密鍵が環境変数 {ADMIN_SECRET} に無い")
    return Key.from_secret(bytes.fromhex(secret))


class Admin:
    def __init__(self, relay_url: str, service_url: str, key: Key):
        self.relay_url = relay_url
        self.service_url = service_url
        self.key = key

    def tags(self, body: bytes) -> list[list[str]]:
        return [
            ["u", self.service_url],
            ["method", "POST"],
            ["payload", payload_hash(body)],
            ["nonce", unique_text()],
        ]

    def post(self, body: bytes, event: dict[str, Any] | None = None):
        event = event or make_event(self.key, kind=KIND_HTTP_AUTH, tags=self.tags(body))
        return post_management_request(self.relay_url, body, encode_authorization(event))

    def call(self, method: str, *params: Any) -> Any:
        return decode_response(self.post(encode_request(method, params)))

    def listed(self, method: str, name: str) -> dict[str, str | None]:
        return {entry[name]: entry.get("reason") for entry in self.call(method)}


@pytest.fixture
def admin(relay_url, service_url, admin_key) -> Admin:
    return Admin(relay_url, service_url, admin_key)


@pytest.mark.nip("86", level="SHOULD")
def test_request_without_authorization_gets_401(relay_url):
    body = encode_request(LIST_METHOD, ())
    assert post_management_request(relay_url, body, None).status == 401


@pytest.mark.nip("86", level="SHOULD")
def test_key_of_a_stranger_gets_401(relay_url, service_url, key):
    body = encode_request(LIST_METHOD, ())
    event = make_http_auth_event(key, service_url, "POST", body)
    response = post_management_request(relay_url, body, encode_authorization(event))
    assert response.status == 401


def _replace_tag(tags, name, *values):
    return [tag for tag in tags if tag[0] != name] + [[name, value] for value in values]


@pytest.mark.nip("98", level="MUST")
@pytest.mark.parametrize(
    "broken",
    [
        pytest.param(lambda tags: {"kind": KIND_HTTP_AUTH - 1, "tags": tags}, id="kind"),
        pytest.param(lambda tags: {"created_at": now() - 3600, "tags": tags}, id="past"),
        pytest.param(lambda tags: {"created_at": now() + 3600, "tags": tags}, id="future"),
        pytest.param(lambda tags: {"tags": _replace_tag(tags, "u")}, id="no-url"),
        pytest.param(
            lambda tags: {"tags": _replace_tag(tags, "u", "wss://other.example/")}, id="other-url"
        ),
        pytest.param(lambda tags: {"tags": _replace_tag(tags, "method")}, id="no-method"),
        pytest.param(lambda tags: {"tags": _replace_tag(tags, "method", "GET")}, id="other-method"),
    ],
)
def test_event_that_fails_a_check_gets_401(admin, broken):
    body = encode_request(LIST_METHOD, ())
    fields = {"kind": KIND_HTTP_AUTH, **broken(admin.tags(body))}
    assert admin.post(body, make_event(admin.key, **fields)).status == 401
    assert admin.post(body).status == 200


@pytest.mark.nip("86", level="DEFINITION")
@pytest.mark.parametrize("hashes", [(), (payload_hash(b"other"),)], ids=["none", "other-body"])
def test_payload_tag_is_required(admin, hashes):
    body = encode_request(LIST_METHOD, ())
    tags = _replace_tag(admin.tags(body), "payload", *hashes)
    assert admin.post(body, make_event(admin.key, kind=KIND_HTTP_AUTH, tags=tags)).status == 401


@pytest.mark.nip("98", level="DEFINITION")
def test_forged_signature_gets_401(admin, key):
    body = encode_request(LIST_METHOD, ())
    event = make_event(key, kind=KIND_HTTP_AUTH, tags=admin.tags(body))
    forged = {**event, "pubkey": admin.key.pubkey}
    assert admin.post(body, forged).status == 401


@pytest.mark.unspecified
def test_authorization_event_can_be_used_once(admin):
    body = encode_request(LIST_METHOD, ())
    event = make_event(admin.key, kind=KIND_HTTP_AUTH, tags=admin.tags(body))
    assert [admin.post(body, event).status for _ in range(2)] == [200, 401]


@pytest.mark.nip("86", level="DEFINITION")
def test_supported_methods_are_listed_without_itself(admin):
    methods = admin.call("supportedmethods")
    assert LIST_METHOD in methods
    assert "supportedmethods" not in methods


@pytest.mark.nip("86", level="DEFINITION")
async def test_banned_pubkey_cannot_publish(admin, relay_url, key):
    event = make_event(key, content=unique_text())
    async with await open_relay(relay_url) as client:
        assert admin.call("banpubkey", key.pubkey, "test") is True
        assert admin.listed("listbannedpubkeys", "pubkey")[key.pubkey] == "test"
        ok = await client.publish(event)
        assert not ok.accepted
        assert_reason_prefix(ok)
        assert admin.call("unbanpubkey", key.pubkey) is True
        assert key.pubkey not in admin.listed("listbannedpubkeys", "pubkey")
        await publish_accepted(client, event)


@pytest.mark.nip("86", level="DEFINITION")
async def test_banned_event_is_refused(admin, relay_url, key):
    event, other = (make_event(key, content=unique_text()) for _ in range(2))
    async with await open_relay(relay_url) as client:
        assert admin.call("banevent", event["id"]) is True
        assert event["id"] in admin.listed("listbannedevents", "id")
        assert not (await client.publish(event)).accepted
        await publish_accepted(client, other)
        assert admin.call("unbanevent", event["id"]) is True
        await publish_accepted(client, event)


@pytest.mark.nip("86", level="SHOULD")
@pytest.mark.parametrize("noun,name", [("pubkey", "pubkey"), ("event", "id")])
def test_ban_and_allow_exclude_each_other(admin, key, noun, name):
    def state() -> tuple[bool, bool]:
        lists = (f"listbanned{noun}s", f"listallowed{noun}s")
        banned, allowed = (key.pubkey in admin.listed(method, name) for method in lists)
        return banned, allowed

    for verb, expected in [
        ("ban", (True, False)),
        ("allow", (False, True)),
        ("ban", (True, False)),
        ("unban", (False, False)),
        ("allow", (False, True)),
        ("unallow", (False, False)),
    ]:
        assert admin.call(f"{verb}{noun}", key.pubkey) is True
        assert state() == expected, verb


@pytest.mark.nip("86", level="DEFINITION")
async def test_disallowed_kind_is_refused(admin, relay_url, key):
    event = make_event(key, kind=UNUSUAL_KIND, content=unique_text())
    async with await open_relay(relay_url) as client:
        assert admin.call("disallowkind", UNUSUAL_KIND) is True
        assert UNUSUAL_KIND in admin.call("listdisallowedkinds")
        assert not (await client.publish(event)).accepted
        assert admin.call("allowkind", UNUSUAL_KIND) is True
        assert UNUSUAL_KIND not in admin.call("listdisallowedkinds")
        assert UNUSUAL_KIND in admin.call("listallowedkinds")
        await publish_accepted(client, event)


@pytest.mark.nip("86", level="DEFINITION")
def test_blocked_address_is_listed_until_unblocked(admin):
    assert admin.call("blockip", DOCUMENTATION_ADDRESS, "test") is True
    assert admin.listed("listblockedips", "ip")[DOCUMENTATION_ADDRESS] == "test"
    assert admin.call("unblockip", DOCUMENTATION_ADDRESS) is True
    assert DOCUMENTATION_ADDRESS not in admin.listed("listblockedips", "ip")


@pytest.mark.nip("86", level="DEFINITION")
@pytest.mark.parametrize(
    "method,field,value",
    [
        ("changerelayname", "name", "test name"),
        ("changerelaydescription", "description", "test description"),
        ("changerelayicon", "icon", "https://relay.example/test.png"),
    ],
)
def test_changed_information_is_returned(admin, relay_url, method, field, value):
    before = fetch_relay_info(relay_url).get(field, "")
    assert admin.call(method, value) is True
    try:
        assert fetch_relay_info(relay_url)[field] == value
    finally:
        assert admin.call(method, before) is True
    assert fetch_relay_info(relay_url).get(field, "") == before
