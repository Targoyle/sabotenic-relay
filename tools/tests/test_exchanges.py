import contextlib
import json

import pytest
from websockets.asyncio.server import serve

from ..nostr import exchanges
from ..nostr.client import RelayClient
from ..nostr.event import Key, make_event, to_json
from ..nostr.exchanges import Exchanges, recorded_exchanges


async def _answer_with_a_notice(websocket):
    async for _ in websocket:
        await websocket.send(to_json(["NOTICE", "hello"]))


@contextlib.asynccontextmanager
async def _two_clients():
    async with serve(_answer_with_a_notice, "127.0.0.1", 0) as server:
        url = f"ws://127.0.0.1:{server.sockets[0].getsockname()[1]}"
        async with await RelayClient.open(url) as first, await RelayClient.open(url) as second:
            yield first, second


def _without_times(description: str) -> list[str]:
    return [line.split(" 秒 ", 1)[1] for line in description.splitlines()]


async def test_messages_of_every_connection_are_recorded_in_order():
    event = make_event(Key.random(), created_at=1_700_000_000, content="x" * 5000)
    with recorded_exchanges() as recorded:
        async with _two_clients() as (first, second):
            await second.send(["EVENT", event])
            await second.recv()
            await first.send_raw("[broken")
            await first.recv()
    summary = json.dumps(
        {"id": event["id"][:12], "kind": event["kind"], "created_at": 1_700_000_000},
        separators=(",", ":"),
    )
    assert _without_times(recorded.describe()) == [
        f'接続 2 送信 ["EVENT",{summary}]',
        '接続 2 受信 ["NOTICE","hello"]',
        "接続 1 送信 '[broken'",
        '接続 1 受信 ["NOTICE","hello"]',
    ]


async def test_nothing_is_recorded_outside_of_a_recording():
    with recorded_exchanges() as recorded:
        pass
    async with _two_clients() as (first, _):
        await first.send(["REQ", "s", {}])
        await first.recv()
    assert recorded.describe() == ""


def test_old_exchanges_and_long_messages_are_shortened(monkeypatch):
    monkeypatch.setattr(exchanges, "MAX_EXCHANGES", 2)
    recorded = Exchanges()
    record = recorded.record_of_new_connection()
    for data in ["[1]", "[2]", to_json(["NOTICE", "長" * 1000])]:
        record("受信", data)
    omitted, second, long = recorded.describe().splitlines()
    assert omitted == "（古い 1 件は省略）"
    assert second.endswith("接続 1 受信 [2]")
    assert len(long) < 400 and long.endswith("文字）")


@pytest.mark.parametrize("data", [b"\xff\xfe", "[" * 100_000, "\ud800", '["\\ud800"]', "{}", "1"])
def test_unreadable_messages_can_be_described(data):
    recorded = Exchanges()
    recorded.record_of_new_connection()("受信", data)
    recorded.describe().encode()
