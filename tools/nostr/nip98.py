import base64
import binascii
import hashlib
import json
from typing import Any

from .event import Key, compute_id, make_event, structure_error, to_json, verify_signature_over_id

KIND_HTTP_AUTH = 27235
SCHEME = "Nostr"
MAX_AUTH_AGE_SECONDS = 60


class HttpAuthError(ValueError):
    pass


def payload_hash(body: bytes) -> str:
    return hashlib.sha256(body).hexdigest()


def make_http_auth_event(
    key: Key, url: str, method: str, body: bytes | None = None, created_at: int | None = None
) -> dict[str, Any]:
    tags = [["u", url], ["method", method]]
    if body is not None:
        tags.append(["payload", payload_hash(body)])
    return make_event(key, kind=KIND_HTTP_AUTH, tags=tags, created_at=created_at)


def encode_authorization(event: dict[str, Any]) -> str:
    return f"{SCHEME} {base64.b64encode(to_json(event).encode('utf-8')).decode('ascii')}"


def decode_authorization(header: str) -> dict[str, Any]:
    scheme, _, credentials = header.strip().partition(" ")
    if scheme.lower() != SCHEME.lower():
        raise HttpAuthError(f"authorization scheme must be {SCHEME}")
    unpadded = credentials.strip().rstrip("=")
    padded = unpadded + "=" * (-len(unpadded) % 4)
    try:
        event = json.loads(base64.b64decode(padded, validate=True))
    except (binascii.Error, ValueError, RecursionError):
        raise HttpAuthError("credentials must be a base64 encoded JSON event") from None
    error = structure_error(event)
    if error is not None:
        raise HttpAuthError(error)
    return event


def _only_tag_value(event: dict[str, Any], name: str) -> str | None:
    values = [tag[1] for tag in event["tags"] if len(tag) >= 2 and tag[0] == name]
    return values[0] if len(values) == 1 else None


def verify_authorization(
    header: str,
    *,
    url: str,
    method: str,
    now: float,
    body: bytes = b"",
    payload_required: bool = False,
) -> str:
    event = decode_authorization(header)
    if compute_id(event) != event["id"]:
        raise HttpAuthError("id does not match the event")
    if not verify_signature_over_id(event):
        raise HttpAuthError("signature verification failed")
    if event["kind"] != KIND_HTTP_AUTH:
        raise HttpAuthError(f"kind must be {KIND_HTTP_AUTH}")
    if abs(event["created_at"] - now) > MAX_AUTH_AGE_SECONDS:
        raise HttpAuthError("created_at is too far from the current time")
    if _only_tag_value(event, "u") != url:
        raise HttpAuthError("u does not match the request URL")
    if _only_tag_value(event, "method") != method:
        raise HttpAuthError("method does not match the request method")
    has_payload = any(tag and tag[0] == "payload" for tag in event["tags"])
    if (payload_required or has_payload) and _only_tag_value(event, "payload") != payload_hash(
        body
    ):
        raise HttpAuthError("payload does not match the request body")
    return event["pubkey"]
