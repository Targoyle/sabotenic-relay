import json

import pytest
from websockets.asyncio.server import serve

from ..nostr.client import Closed, RelayClient
from ..nostr.event import to_json


async def _answer_with_extra_elements(websocket):
    async for data in websocket:
        message = json.loads(data)
        if message[0] == "EVENT":
            reply = ["OK", message[1]["id"], False, "rate-limited: slow down", "1000"]
        else:
            reply = ["CLOSED", message[1], "rate-limited: slow down", "2500"]
        await websocket.send(to_json(reply))


async def test_extra_elements_in_ok_and_closed_are_accepted():
    async with serve(_answer_with_extra_elements, "127.0.0.1", 0) as server:
        url = f"ws://127.0.0.1:{server.sockets[0].getsockname()[1]}"
        async with await RelayClient.open(url) as client:
            ok = await client.publish({"id": "0" * 64})
            assert (ok.accepted, ok.message) == (False, "rate-limited: slow down")
            assert ok.raw[4:] == ["1000"]
            for ask in (client.req, client.count):
                with pytest.raises(Closed) as closed:
                    await ask("s", {})
                assert closed.value.message == "rate-limited: slow down"


async def _end_with_hints(websocket):
    async for data in websocket:
        message = json.loads(data)
        if message[0] == "REQ":
            await websocket.send(to_json(["EVENT", message[1], {"id": "0" * 64}]))
            await websocket.send(to_json(["EOSE", message[1], ["finish", "unknown"]]))


async def test_hints_in_eose_are_accepted():
    async with serve(_end_with_hints, "127.0.0.1", 0) as server:
        url = f"ws://127.0.0.1:{server.sockets[0].getsockname()[1]}"
        async with await RelayClient.open(url) as client:
            for _ in range(2):
                assert await client.req("s", {}) == [{"id": "0" * 64}]
