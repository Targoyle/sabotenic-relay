import asyncio
import json
from collections.abc import Callable
from dataclasses import dataclass
from typing import Any, Self

from websockets.asyncio.client import ClientConnection, connect, unix_connect

from .event import to_json
from .net import UNIX_SOCKET_UNSUPPORTED, unix_sockets_supported

Message = list[Any]
Predicate = Callable[[Message], bool]


class ProtocolError(Exception):
    pass


class Closed(Exception):
    def __init__(self, subscription_id: str, message: str):
        super().__init__(f"CLOSED {subscription_id}: {message}")
        self.subscription_id = subscription_id
        self.message = message


@dataclass
class Ok:
    accepted: bool
    message: str
    raw: Message


def is_for(message: Message, subscription_id: str, *types: str) -> bool:
    return len(message) >= 2 and message[0] in types and message[1] == subscription_id


def open_websocket(url: str, unix_socket: str | None = None, **options: Any) -> connect:
    if unix_socket is None:
        return connect(url, **options)
    if not unix_sockets_supported():
        raise OSError(UNIX_SOCKET_UNSUPPORTED)
    return unix_connect(unix_socket, url, **options)


class RelayClient:
    def __init__(self, websocket: ClientConnection, timeout: float):
        self._websocket = websocket
        self._pending: list[Message] = []
        self.timeout = timeout

    @classmethod
    async def open(
        cls,
        url: str,
        *,
        timeout: float = 5.0,
        compression: str | None = "deflate",
        max_size: int = 16 * 1024 * 1024,
        unix_socket: str | None = None,
    ) -> "RelayClient":
        websocket = await open_websocket(
            url,
            unix_socket,
            compression=compression,
            max_size=max_size,
            open_timeout=timeout,
            close_timeout=1,
            proxy=None,
        )
        return cls(websocket, timeout)

    async def __aenter__(self) -> Self:
        return self

    async def __aexit__(self, *_exc: object) -> None:
        await self.close()

    async def close(self) -> None:
        await self._websocket.close()

    async def send_raw(self, data: str | bytes) -> None:
        await self._websocket.send(data)

    async def send(self, message: Message) -> None:
        await self.send_raw(to_json(message))

    async def recv(
        self, predicate: Predicate | None = None, timeout: float | None = None
    ) -> Message:
        for index, message in enumerate(self._pending):
            if predicate is None or predicate(message):
                return self._pending.pop(index)

        loop = asyncio.get_running_loop()
        deadline = loop.time() + (self.timeout if timeout is None else timeout)
        while True:
            remaining = deadline - loop.time()
            if remaining <= 0:
                raise TimeoutError("応答がタイムアウトした")
            data = await asyncio.wait_for(self._websocket.recv(), remaining)
            message = json.loads(data)
            if not isinstance(message, list) or not message:
                raise ProtocolError(f"メッセージが配列形式ではない: {data[:200]!r}")
            if predicate is None or predicate(message):
                return message
            self._pending.append(message)

    def _discard(self, subscription_id: str) -> None:
        self._pending = [
            message
            for message in self._pending
            if not is_for(message, subscription_id, "EVENT", "EOSE", "CLOSED", "COUNT")
        ]

    async def publish(self, event: dict[str, Any], timeout: float | None = None) -> Ok:
        await self.send(["EVENT", event])
        message = await self.recv(lambda m: is_for(m, event["id"], "OK"), timeout)
        if len(message) < 4 or not isinstance(message[2], bool) or not isinstance(message[3], str):
            raise ProtocolError(f"OK メッセージの形式が不正: {message}")
        return Ok(message[2], message[3], message)

    async def req(
        self, subscription_id: str, *filters: dict[str, Any], timeout: float | None = None
    ) -> list[dict[str, Any]]:
        self._discard(subscription_id)
        await self.send(["REQ", subscription_id, *filters])
        events = []
        while True:
            message = await self.recv(
                lambda m: is_for(m, subscription_id, "EVENT", "EOSE", "CLOSED"), timeout
            )
            if message[0] == "EOSE":
                return events
            if message[0] == "CLOSED":
                raise Closed(subscription_id, message[2] if len(message) > 2 else "")
            events.append(message[2])

    async def next_event(
        self, subscription_id: str, timeout: float | None = None
    ) -> dict[str, Any]:
        message = await self.recv(lambda m: is_for(m, subscription_id, "EVENT"), timeout)
        return message[2]

    async def expect_no_event(self, subscription_id: str, quiet: float = 0.3) -> None:
        try:
            event = await self.next_event(subscription_id, quiet)
        except TimeoutError:
            return
        raise AssertionError(f"受信されないはずのイベントを受信した: {event}")

    async def close_subscription(self, subscription_id: str) -> None:
        await self.send(["CLOSE", subscription_id])
        self._discard(subscription_id)

    async def count(
        self, query_id: str, *filters: dict[str, Any], timeout: float | None = None
    ) -> dict[str, Any]:
        self._discard(query_id)
        await self.send(["COUNT", query_id, *filters])
        message = await self.recv(lambda m: is_for(m, query_id, "COUNT", "CLOSED"), timeout)
        if message[0] == "CLOSED":
            raise Closed(query_id, message[2] if len(message) > 2 else "")
        return message[2]
