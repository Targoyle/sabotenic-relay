from collections.abc import Iterable
from typing import Any

from .event import Key, make_event
from .net import normalize_relay_url

KIND_CLIENT_AUTH = 22242
AUTH_REQUIRED = "auth-required"
RESTRICTED = "restricted"
MAX_AUTH_AGE_SECONDS = 600


def make_auth_event(
    key: Key, relay_url: str, challenge: str, created_at: int | None = None
) -> dict[str, Any]:
    tags = [["relay", relay_url], ["challenge", challenge]]
    return make_event(key, kind=KIND_CLIENT_AUTH, tags=tags, created_at=created_at)


def reason_prefix(message: str) -> str:
    prefix, separator, _ = message.partition(":")
    return prefix if separator else ""


def is_auth_required(message: str) -> bool:
    return reason_prefix(message) == AUTH_REQUIRED


def is_restricted(message: str) -> bool:
    return reason_prefix(message) == RESTRICTED


def _tag_values(event: dict[str, Any], name: str) -> list[str]:
    return [tag[1] for tag in event["tags"] if len(tag) >= 2 and tag[0] == name]


def auth_event_error(
    event: dict[str, Any], challenge: str, relay_urls: Iterable[str], now: float
) -> str | None:
    if event["kind"] != KIND_CLIENT_AUTH:
        return f"kind must be {KIND_CLIENT_AUTH}"
    if abs(event["created_at"] - now) > MAX_AUTH_AGE_SECONDS:
        return "created_at is too far from the current time"
    if _tag_values(event, "challenge") != [challenge]:
        return "challenge does not match"
    own_urls = {normalize_relay_url(url) for url in relay_urls}
    named_urls = _tag_values(event, "relay")
    if len(named_urls) != 1 or normalize_relay_url(named_urls[0]) not in own_urls - {None}:
        return "relay does not match"
    return None
