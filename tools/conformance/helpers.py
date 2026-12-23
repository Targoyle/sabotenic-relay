import contextlib
import re
import secrets
import time
from typing import Any

import pytest

from ..nostr.client import Message, Ok, RelayClient, is_for
from ..nostr.event import HEX64, Key
from ..nostr.nip11 import fetch_relay_info

REASON_WITH_PREFIX = re.compile(r"[a-z][a-z-]*:.*", re.DOTALL)


CHALLENGE_PATIENCE = 1.0


def skip_unless_supported(relay_url: str, nip: int) -> None:
    if nip not in fetch_relay_info(relay_url).get("supported_nips", []):
        pytest.skip(f"対象リレーは NIP-{nip:02d} に対応していない")


def expect_recommended(condition: bool, behaviour: str) -> None:
    if not condition:
        pytest.xfail(f"推奨される動作（SHOULD）をしない: {behaviour}")


async def authenticate_if_challenged(client: RelayClient, service_url: str, key: Key) -> None:
    with contextlib.suppress(TimeoutError):
        await client.authenticate(key, service_url, CHALLENGE_PATIENCE)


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
        assert ok.accepted, f"イベントが受理されなかった: {ok.message!r} {event}"


async def publish_in_batches(
    client: RelayClient, events: list[dict[str, Any]], batch_size: int = 100
) -> None:
    for start in range(0, len(events), batch_size):
        batch = events[start : start + batch_size]
        for event in batch:
            await client.send(["EVENT", event])
        for event in batch:
            await _expect_ok_true(client, event["id"])


async def _expect_ok_true(client: RelayClient, event_id: str) -> None:
    reply = await client.recv(lambda m: is_for(m, event_id, "OK"))
    assert reply[2] is True, f"イベントが受理されなかった: {reply}"


async def query_once(client: RelayClient, *filters: dict[str, Any]) -> list[dict[str, Any]]:
    subscription_id = f"q-{unique_text()}"
    events = await client.req(subscription_id, *filters)
    await client.close_subscription(subscription_id)
    return events


async def ids_still_returned(client: RelayClient, *events: dict[str, Any]) -> set[str]:
    return set(ids(await query_once(client, {"ids": ids(list(events))})))


def is_readable_id(value: Any) -> bool:
    return isinstance(value, str) and HEX64.fullmatch(value) is not None


async def reply_to_broken_event(client: RelayClient, event_id: Any) -> Message:
    if not is_readable_id(event_id):
        return await client.recv(lambda m: m[0] in ("OK", "NOTICE"))
    try:
        return await client.recv(lambda m: is_for(m, event_id, "OK"))
    except TimeoutError:
        raise AssertionError("ID を解析できるイベントに対して OK が返らない") from None


def is_refusal(message: Message, event_id: Any) -> bool:
    if message[0] == "NOTICE":
        return not is_readable_id(event_id)
    if message[0] != "OK" or message[2] is not False:
        return False
    return not isinstance(event_id, str) or message[1] == event_id


async def assert_connection_usable(client: RelayClient) -> None:
    subscription_id = f"alive-{unique_text()}"
    assert await client.req(subscription_id, {"ids": ["0" * 64]}) == []
    await client.close_subscription(subscription_id)


def assert_reason_prefix(ok: Ok, *prefixes: str) -> None:
    assert REASON_WITH_PREFIX.fullmatch(ok.message), f"理由メッセージの形式が不正: {ok.message!r}"
    if prefixes:
        assert ok.message.split(":", 1)[0] in prefixes, ok.message
