import contextlib
import json

import pytest
from websockets.asyncio.server import serve

from ..nostr.client import Closed, ProtocolError, RelayClient, SyncRefused
from ..nostr.event import to_json
from ..nostr.negentropy import NegentropyError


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


@contextlib.asynccontextmanager
async def scripted_relay(*messages):
    async def send_all(websocket):
        for message in messages:
            await websocket.send(to_json(message))
        await websocket.wait_closed()

    async with (
        serve(send_all, "127.0.0.1", 0) as server,
        await RelayClient.open(f"ws://127.0.0.1:{server.sockets[0].getsockname()[1]}") as client,
    ):
        yield client


async def test_challenge_is_remembered_and_not_returned_as_a_message():
    async with scripted_relay(["AUTH", "first"], ["NOTICE", "a"], ["AUTH", "second"]) as client:
        assert await client.recv() == ["NOTICE", "a"]
        assert client.challenge == "first"
        with pytest.raises(TimeoutError):
            await client.recv(timeout=0.2)
        assert client.challenge == "second"


async def test_messages_before_the_challenge_are_kept():
    async with scripted_relay(["NOTICE", "a"], ["AUTH", "late"]) as client:
        assert await client.wait_for_challenge() == "late"
        assert await client.recv() == ["NOTICE", "a"]


async def test_malformed_challenge_is_a_protocol_error():
    async with scripted_relay(["AUTH", {"id": "x"}]) as client:
        with pytest.raises(ProtocolError):
            await client.wait_for_challenge()


async def test_sync_error_carries_reason_and_extra_elements():
    refused = ["NEG-ERR", "s", "blocked: this query is too big", 5000]
    async with scripted_relay(["NEG-MSG", "other", "61"], refused) as client:
        with pytest.raises(SyncRefused) as error:
            await client.neg_msg("s", b"\x61")
        assert error.value.reason == "blocked: this query is too big"
        assert error.value.raw == refused


async def test_sync_reply_must_be_hex():
    async with scripted_relay(["NEG-MSG", "s", "6"]) as client:
        with pytest.raises(NegentropyError):
            await client.neg_msg("s", b"\x61")
