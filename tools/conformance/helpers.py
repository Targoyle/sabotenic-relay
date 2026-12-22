import re
import secrets
import time
from typing import Any

from ..nostr.client import Message, Ok, RelayClient

REASON_WITH_PREFIX = re.compile(r"[a-z][a-z-]*:.*", re.DOTALL)


def now() -> int:
    return int(time.time())


def recent_past_timestamp() -> int:
    return now() - 1000


def unique_text() -> str:
    return secrets.token_hex(8)


def ids(events: list[dict[str, Any]]) -> list[str]:
    return [event["id"] for event in events]


def open_relay(url: str):
    return RelayClient.open(url)


async def publish_accepted(client: RelayClient, *events: dict[str, Any]) -> None:
    for event in events:
        ok = await client.publish(event)
        assert ok.accepted, f"受け付けられなかった: {ok.message!r} {event}"


async def query_once(client: RelayClient, *filters: dict[str, Any]) -> list[dict[str, Any]]:
    subscription_id = f"q-{unique_text()}"
    events = await client.req(subscription_id, *filters)
    await client.close_subscription(subscription_id)
    return events


async def ids_still_returned(client: RelayClient, *events: dict[str, Any]) -> set[str]:
    return set(ids(await query_once(client, {"ids": ids(list(events))})))


def is_refusal(message: Message, event_id: Any) -> bool:
    if message[0] == "NOTICE":
        return True
    if message[0] != "OK" or message[2] is not False:
        return False
    return not isinstance(event_id, str) or message[1] == event_id


async def assert_connection_usable(client: RelayClient) -> None:
    subscription_id = f"alive-{unique_text()}"
    assert await client.req(subscription_id, {"ids": ["0" * 64]}) == []
    await client.close_subscription(subscription_id)


def assert_reason_prefix(ok: Ok, *prefixes: str) -> None:
    assert REASON_WITH_PREFIX.fullmatch(ok.message), f"理由文の形が違う: {ok.message!r}"
    if prefixes:
        assert ok.message.split(":", 1)[0] in prefixes, ok.message
