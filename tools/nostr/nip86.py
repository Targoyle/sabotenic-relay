import json
from typing import Any

from .event import Key, to_json
from .nip11 import HttpResponse, http_request, http_url
from .nip98 import encode_authorization, make_http_auth_event

MIME = "application/nostr+json+rpc"


class ManagementError(Exception):
    pass


class ManagementHttpError(ManagementError):
    def __init__(self, status: int):
        super().__init__(f"management API returned HTTP status {status}")
        self.status = status


def encode_request(method: str, params: tuple[Any, ...]) -> bytes:
    return to_json({"method": method, "params": list(params)}).encode("utf-8")


def post_management_request(
    relay_url: str,
    body: bytes,
    authorization: str | None,
    timeout: float = 5.0,
    extra_headers: dict[str, str] | None = None,
) -> HttpResponse:
    headers = {**(extra_headers or {}), "Content-Type": MIME}
    if authorization is not None:
        headers["Authorization"] = authorization
    return http_request(http_url(relay_url), "POST", headers, body, timeout)


def decode_response(response: HttpResponse) -> Any:
    if response.status != 200:
        raise ManagementHttpError(response.status)
    try:
        reply = json.loads(response.body)
    except ValueError:
        raise ManagementError("response is not JSON") from None
    if not isinstance(reply, dict):
        raise ManagementError("response is not an object")
    if reply.get("error"):
        raise ManagementError(str(reply["error"]))
    if "result" not in reply:
        raise ManagementError("response has no result")
    return reply["result"]


def call(
    relay_url: str,
    key: Key,
    method: str,
    *params: Any,
    signed_url: str | None = None,
    timeout: float = 5.0,
) -> Any:
    body = encode_request(method, params)
    event = make_http_auth_event(key, signed_url or relay_url, "POST", body)
    return decode_response(
        post_management_request(relay_url, body, encode_authorization(event), timeout)
    )
