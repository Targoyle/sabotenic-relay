from collections.abc import Iterable
from typing import Any

from .event import Key, make_event
from .net import normalize_relay_url

KIND_REQUEST_TO_VANISH = 62
ALL_RELAYS = "ALL_RELAYS"


def make_vanish_request(
    key: Key, *relays: str, content: str = "", created_at: int | None = None
) -> dict[str, Any]:
    return make_event(
        key,
        kind=KIND_REQUEST_TO_VANISH,
        content=content,
        tags=[["relay", relay] for relay in relays],
        created_at=created_at,
    )


def named_relays(event: dict[str, Any]) -> list[str]:
    return [tag[1] for tag in event["tags"] if len(tag) >= 2 and tag[0] == "relay"]


def asks_relay_to_vanish(event: dict[str, Any], relay_urls: Iterable[str]) -> bool:
    if event["kind"] != KIND_REQUEST_TO_VANISH:
        return False
    own_urls = {normalize_relay_url(url) for url in relay_urls} - {None}
    return any(
        relay == ALL_RELAYS or normalize_relay_url(relay) in own_urls
        for relay in named_relays(event)
    )
