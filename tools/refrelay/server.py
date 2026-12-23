import asyncio
import json
import logging
import time
from http import HTTPStatus
from typing import Any

from websockets.asyncio.server import Server, ServerConnection, serve
from websockets.exceptions import ConnectionClosed
from websockets.http11 import Request, Response

from ..nostr.event import (
    FIELDS,
    compute_id,
    is_utf8_encodable,
    structure_error,
    to_json,
    verify_signature_over_id,
)
from ..nostr.nip11 import MIME
from .filters import Filter, FilterError, matches, parse_filter
from .store import Store

MAX_MESSAGE_BYTES = 1024 * 1024
MAX_SUBSCRIPTION_ID = 64
LISTEN_HOST = "127.0.0.1"
SINGLE_ENDPOINT_PATH = "/"
MAX_QUEUED_MESSAGES_BEFORE_ABORT = 100_000

RELAY_INFO = {
    "name": "sabotenic refrelay",
    "description": "適合性の検査に使う参照用のリレー。メモリの中だけで動く。",
    "supported_nips": [1, 9, 11, 40, 45, 70],
    "version": "0.1.0",
    "limitation": {
        "max_message_length": MAX_MESSAGE_BYTES,
        "max_subid_length": MAX_SUBSCRIPTION_ID,
    },
}

logger = logging.getLogger(__name__)


class Connection:
    def __init__(self, websocket: ServerConnection) -> None:
        self.websocket = websocket
        self.subscriptions: dict[str, list[Filter]] = {}
        self.outbox: asyncio.Queue[str] = asyncio.Queue()

    def send(self, *message: Any) -> None:
        if self.outbox.qsize() >= MAX_QUEUED_MESSAGES_BEFORE_ABORT:
            logger.warning("送るものがたまりすぎた接続を閉じる")
            self.websocket.transport.abort()
            return
        self.outbox.put_nowait(to_json(list(message)))

    async def write_loop(self) -> None:
        try:
            while True:
                await self.websocket.send(await self.outbox.get())
        except ConnectionClosed:
            pass


def _reject_non_json_constant(name: str) -> None:
    raise ValueError(f"not a JSON value: {name}")


def _echoable(value: Any) -> bool:
    return isinstance(value, str) and is_utf8_encodable(value)


async def _yield_to_writer_tasks() -> None:
    await asyncio.sleep(0)


def _id_matches(event: dict[str, Any]) -> bool:
    return any(
        compute_id(event, escape_other_controls=escaped) == event["id"] for escaped in (False, True)
    )


def _without_extra_fields(event: dict[str, Any]) -> dict[str, Any]:
    return {name: event[name] for name in FIELDS}


class RefRelay:
    def __init__(self) -> None:
        self.store = Store()
        self.connections: set[Connection] = set()

    def serve(self, port: int) -> serve:
        return serve(
            self.handle,
            LISTEN_HOST,
            port,
            process_request=self.process_request,
            max_size=MAX_MESSAGE_BYTES,
        )

    def process_request(self, connection: ServerConnection, request: Request) -> Response | None:
        if request.path.split("?", 1)[0] != SINGLE_ENDPOINT_PATH:
            return connection.respond(HTTPStatus.NOT_FOUND, "not found\n")
        upgrade = ",".join(request.headers.get_all("Upgrade")).lower()
        accept = ",".join(request.headers.get_all("Accept"))
        if "websocket" in upgrade or MIME not in accept:
            return None
        response = connection.respond(HTTPStatus.OK, json.dumps(RELAY_INFO, ensure_ascii=False))
        del response.headers["Content-Type"]
        response.headers["Content-Type"] = MIME
        response.headers["Access-Control-Allow-Origin"] = "*"
        response.headers["Access-Control-Allow-Headers"] = "*"
        response.headers["Access-Control-Allow-Methods"] = "GET, OPTIONS"
        return response

    async def handle(self, websocket: ServerConnection) -> None:
        connection = Connection(websocket)
        writer = asyncio.create_task(connection.write_loop())
        self.connections.add(connection)
        try:
            async for data in websocket:
                self.on_message(connection, data)
                await _yield_to_writer_tasks()
        except ConnectionClosed:
            pass
        finally:
            self.connections.discard(connection)
            writer.cancel()

    def on_message(self, connection: Connection, data: str | bytes) -> None:
        if not isinstance(data, str):
            connection.send("NOTICE", "invalid: binary messages are not supported")
            return
        try:
            message = json.loads(data, parse_constant=_reject_non_json_constant)
        except (ValueError, RecursionError):
            connection.send("NOTICE", "invalid: could not parse JSON")
            return
        if not isinstance(message, list) or not message or not isinstance(message[0], str):
            connection.send("NOTICE", "invalid: message must be an array that starts with a type")
            return
        handler = {
            "EVENT": self.on_event,
            "REQ": self.on_req,
            "CLOSE": self.on_close,
            "COUNT": self.on_count,
        }.get(message[0])
        if handler is None:
            connection.send("NOTICE", "unsupported: unknown message type")
            return
        handler(connection, message[1:])

    def on_event(self, connection: Connection, arguments: list[Any]) -> None:
        if len(arguments) != 1 or not isinstance(arguments[0], dict):
            connection.send("NOTICE", "invalid: EVENT takes one event object")
            return
        raw = arguments[0]
        error = structure_error(raw)
        if error is not None:
            if _echoable(raw.get("id")):
                connection.send("OK", raw["id"], False, f"invalid: {error}")
            else:
                connection.send("NOTICE", f"invalid: {error}")
            return
        event = _without_extra_fields(raw)
        if not _id_matches(event):
            connection.send("OK", event["id"], False, "invalid: id does not match the event")
            return
        if not verify_signature_over_id(event):
            connection.send("OK", event["id"], False, "invalid: signature verification failed")
            return
        result = self.store.add(event, time.time())
        connection.send("OK", event["id"], result.accepted, result.message)
        if result.broadcast:
            self.broadcast(event)

    def broadcast(self, event: dict[str, Any]) -> None:
        for connection in list(self.connections):
            for subscription_id, filters in connection.subscriptions.items():
                if any(matches(filter_, event) for filter_ in filters):
                    connection.send("EVENT", subscription_id, event)

    def _parse_query(
        self, connection: Connection, verb: str, arguments: list[Any]
    ) -> tuple[str, list[Filter]] | None:
        if not arguments or not _echoable(arguments[0]):
            connection.send("NOTICE", f"invalid: {verb} needs a subscription id")
            return None
        subscription_id, raw_filters = arguments[0], arguments[1:]
        if verb == "REQ":
            connection.subscriptions.pop(subscription_id, None)
        if not 1 <= len(subscription_id) <= MAX_SUBSCRIPTION_ID:
            reason = "invalid: subscription id must be 1 to 64 characters"
        elif not raw_filters:
            reason = f"invalid: {verb} needs at least one filter"
        else:
            try:
                return subscription_id, [parse_filter(raw) for raw in raw_filters]
            except FilterError as error:
                reason = str(error)
        connection.send("CLOSED", subscription_id, reason)
        return None

    def on_req(self, connection: Connection, arguments: list[Any]) -> None:
        query = self._parse_query(connection, "REQ", arguments)
        if query is None:
            return
        subscription_id, filters = query
        for event in self.store.query(filters, time.time()):
            connection.send("EVENT", subscription_id, event)
        connection.send("EOSE", subscription_id)
        connection.subscriptions[subscription_id] = filters

    def on_close(self, connection: Connection, arguments: list[Any]) -> None:
        if len(arguments) != 1 or not isinstance(arguments[0], str):
            connection.send("NOTICE", "invalid: CLOSE takes a subscription id")
            return
        connection.subscriptions.pop(arguments[0], None)

    def on_count(self, connection: Connection, arguments: list[Any]) -> None:
        query = self._parse_query(connection, "COUNT", arguments)
        if query is None:
            return
        query_id, filters = query
        connection.send("COUNT", query_id, {"count": self.store.count(filters, time.time())})


async def run(port: int) -> None:
    server: Server
    async with RefRelay().serve(port) as server:
        print(server.sockets[0].getsockname()[1], flush=True)
        await server.serve_forever()
