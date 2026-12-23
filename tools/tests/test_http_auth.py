import json
import threading
import time
from http.server import BaseHTTPRequestHandler, HTTPServer

import pytest

from ..nostr.event import Key, compute_id, make_event, to_json
from ..nostr.nip86 import (
    MIME,
    ManagementError,
    ManagementHttpError,
    call,
    encode_request,
    post_management_request,
)
from ..nostr.nip98 import (
    HttpAuthError,
    decode_authorization,
    encode_authorization,
    make_http_auth_event,
    payload_hash,
    verify_authorization,
)

ADMIN = Key.from_label("http auth admin")
STRANGER = Key.from_label("http auth stranger")
URL = "https://relay.example/api?x=1"
NOW = 1_700_000_000
BODY = b'{"a":1}'

EVENT_IN_NIP98_EXAMPLE = {
    "id": "fe964e758903360f28d8424d092da8494ed207cba823110be3a57dfe4b578734",
    "pubkey": "63fe6318dc58583cfe16810f86dd09e18bfd76aabc24a0081ce2856f330504ed",
    "content": "",
    "kind": 27235,
    "created_at": 1682327852,
    "tags": [["u", "https://api.snort.social/api/v1/n5sp/list"], ["method", "GET"]],
    "sig": "5ed9d8ec958bc854f997bdc24ac337d005af372324747efe4a00e24f4c30437f"
    "f4dd8308684bed467d9d6be3e5a517bb43b1732cc7d33949a3aaf86705c22184",
}
CREDENTIALS_IN_NIP98_EXAMPLE = (
    "eyJpZCI6ImZlOTY0ZTc1ODkwMzM2MGYyOGQ4NDI0ZDA5MmRhODQ5NGVkMjA3Y2JhODIzMTEwYmUzYTU3ZGZlNGI1"
    "Nzg3MzQiLCJwdWJrZXkiOiI2M2ZlNjMxOGRjNTg1ODNjZmUxNjgxMGY4NmRkMDllMThiZmQ3NmFhYmMyNGEwMDgx"
    "Y2UyODU2ZjMzMDUwNGVkIiwiY29udGVudCI6IiIsImtpbmQiOjI3MjM1LCJjcmVhdGVkX2F0IjoxNjgyMzI3ODUy"
    "LCJ0YWdzIjpbWyJ1IiwiaHR0cHM6Ly9hcGkuc25vcnQuc29jaWFsL2FwaS92MS9uNXNwL2xpc3QiXSxbIm1ldGhv"
    "ZCIsIkdFVCJdXSwic2lnIjoiNWVkOWQ4ZWM5NThiYzg1NGY5OTdiZGMyNGFjMzM3ZDAwNWFmMzcyMzI0NzQ3ZWZl"
    "NGEwMGUyNGY0YzMwNDM3ZmY0ZGQ4MzA4Njg0YmVkNDY3ZDlkNmJlM2U1YTUxN2JiNDNiMTczMmNjN2QzMzk0OWEz"
    "YWFmODY3MDVjMjIxODQifQ"
)


def verify(event, **changes):
    request = {"url": URL, "method": "POST", "now": NOW, "body": BODY, **changes}
    return verify_authorization(encode_authorization(event), **request)


def auth_event(**changes):
    arguments = {"url": URL, "method": "POST", "body": BODY, "created_at": NOW, **changes}
    return make_http_auth_event(ADMIN, **arguments)


def test_nip98_example_header_is_decoded():
    header = f"Nostr {CREDENTIALS_IN_NIP98_EXAMPLE}"
    assert decode_authorization(header) == EVENT_IN_NIP98_EXAMPLE
    assert encode_authorization(EVENT_IN_NIP98_EXAMPLE).rstrip("=") == header


def test_nip98_example_is_refused_because_its_id_does_not_match():
    assert compute_id(EVENT_IN_NIP98_EXAMPLE) != EVENT_IN_NIP98_EXAMPLE["id"]
    with pytest.raises(HttpAuthError, match="id"):
        verify_authorization(
            f"Nostr {CREDENTIALS_IN_NIP98_EXAMPLE}",
            url="https://api.snort.social/api/v1/n5sp/list",
            method="GET",
            now=1682327852,
        )


def test_event_has_the_required_tags():
    event = auth_event()
    assert (event["kind"], event["content"]) == (27235, "")
    assert event["tags"] == [["u", URL], ["method", "POST"], ["payload", payload_hash(BODY)]]
    assert auth_event(body=None)["tags"] == [["u", URL], ["method", "POST"]]


def test_valid_authorization_returns_the_pubkey():
    assert verify(auth_event(), payload_required=True) == ADMIN.pubkey
    assert verify(auth_event(created_at=NOW - 60)) == ADMIN.pubkey
    assert verify(auth_event(body=None)) == ADMIN.pubkey


@pytest.mark.parametrize(
    ("event", "changes", "reason"),
    [
        (auth_event(created_at=NOW - 61), {}, "created_at"),
        (auth_event(created_at=NOW + 61), {}, "created_at"),
        (auth_event(url="https://relay.example/api"), {}, "u does"),
        (auth_event(), {"url": "https://relay.example/api?x=2"}, "u does"),
        (auth_event(method="GET"), {}, "method"),
        (auth_event(), {"body": b"other"}, "payload"),
        (auth_event(body=None), {"payload_required": True}, "payload"),
        (make_event(ADMIN, kind=1, tags=auth_event()["tags"], created_at=NOW), {}, "kind"),
        (make_event(ADMIN, kind=27235, created_at=NOW), {}, "u does"),
        ({**auth_event(), "content": "changed"}, {}, "id"),
        ({**auth_event(), "sig": "0" * 128}, {}, "signature"),
        ({**auth_event(), "pubkey": "short"}, {}, "pubkey"),
    ],
)
def test_bad_event_is_refused(event, changes, reason):
    with pytest.raises(HttpAuthError, match=reason):
        verify(event, **changes)


@pytest.mark.parametrize(
    "header", ["", "Nostr", "Nostr !!!", "Nostr YWJj", "Basic YWJj", "Nostr W10=", "Nostr あ"]
)
def test_unreadable_header_is_refused(header):
    with pytest.raises(HttpAuthError):
        decode_authorization(header)


class ManagementHandler(BaseHTTPRequestHandler):
    def do_POST(self):
        body = self.rfile.read(int(self.headers["Content-Length"]))
        try:
            pubkey = verify_authorization(
                self.headers.get("Authorization", ""),
                url=f"ws://127.0.0.1:{self.server.server_port}",
                method="POST",
                now=time.time(),
                body=body,
                payload_required=True,
            )
        except HttpAuthError:
            return self.reply(401, b"")
        if pubkey != ADMIN.pubkey or self.headers["Content-Type"] != MIME:
            return self.reply(401, b"")
        request = json.loads(body)
        replies = {
            "banpubkey": {"result": True},
            "supportedmethods": {"result": request["params"]},
            "blockip": {"result": None, "error": "bad address"},
            "listbannedevents": [],
        }
        return self.reply(200, to_json(replies.get(request["method"], {})).encode())

    def reply(self, status, body):
        self.send_response(status)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_args):
        pass


@pytest.fixture
def management_url():
    with HTTPServer(("127.0.0.1", 0), ManagementHandler) as server:
        thread = threading.Thread(target=server.serve_forever)
        thread.start()
        yield f"ws://127.0.0.1:{server.server_port}"
        server.shutdown()
        thread.join()


def test_management_request_is_json_with_method_and_params():
    assert encode_request("allowkind", (1,)) == b'{"method":"allowkind","params":[1]}'
    assert encode_request("supportedmethods", ()) == b'{"method":"supportedmethods","params":[]}'


def test_management_call_returns_the_result(management_url):
    assert call(management_url, ADMIN, "banpubkey", STRANGER.pubkey, "spam") is True
    assert call(management_url, ADMIN, "supportedmethods", "x", 1) == ["x", 1]


@pytest.mark.parametrize(
    ("method", "reason"),
    [("blockip", "bad address"), ("unknown", "no result"), ("listbannedevents", "not an object")],
)
def test_management_error_is_raised(management_url, method, reason):
    with pytest.raises(ManagementError, match=reason):
        call(management_url, ADMIN, method)


def test_unauthorized_management_call_is_raised_as_http_error(management_url):
    with pytest.raises(ManagementHttpError) as error:
        call(management_url, STRANGER, "banpubkey", ADMIN.pubkey)
    assert error.value.status == 401
    with pytest.raises(ManagementHttpError):
        call(management_url, ADMIN, "banpubkey", signed_url="http://relay.example/")
    body = encode_request("banpubkey", (STRANGER.pubkey,))
    assert post_management_request(management_url, body, None).status == 401
