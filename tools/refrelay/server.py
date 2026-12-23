import asyncio
import json
import logging
import secrets
import socket
import time
from collections.abc import Callable
from dataclasses import replace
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
from ..nostr.negentropy import (
    INFINITY,
    NegentropyError,
    NegentropyServer,
    decode_hex,
    item_of,
)
from ..nostr.nip11 import MIME
from ..nostr.nip42 import KIND_CLIENT_AUTH, auth_event_error
from .access import Settings, is_visible, read_refusal, write_refusal
from .filters import Filter, FilterError, matches, parse_filter
from .store import Store

MAX_MESSAGE_BYTES = 1024 * 1024
MAX_SUBSCRIPTION_ID = 64
LISTEN_HOST = "127.0.0.1"
SINGLE_ENDPOINT_PATH = "/"
MAX_QUEUED_MESSAGES_BEFORE_ABORT = 100_000

SUPPORTED_NIPS = [1, 9, 11, 40, 42, 45, 62, 70, 77]

logger = logging.getLogger(__name__)


def relay_info(settings: Settings) -> dict[str, Any]:
    return {
        "name": "sabotenic refrelay",
        "description": "適合性テスト用の参照実装リレー（インメモリ動作）。",
        "supported_nips": SUPPORTED_NIPS,
        "version": "0.1.0",
        "limitation": {
            "max_message_length": MAX_MESSAGE_BYTES,
            "max_subid_length": MAX_SUBSCRIPTION_ID,
            "auth_required": settings.auth_required,
        },
    }


class Connection:
    def __init__(self, websocket: ServerConnection) -> None:
        self.websocket = websocket
        self.challenge = secrets.token_hex(16)
        self.pubkeys: set[str] = set()
        self.subscriptions: dict[str, list[Filter]] = {}
        self.syncs: dict[str, NegentropyServer] = {}
        self.outbox: asyncio.Queue[str] = asyncio.Queue()

    def send(self, *message: Any) -> None:
        if self.outbox.qsize() >= MAX_QUEUED_MESSAGES_BEFORE_ABORT:
            logger.warning("送信キューが上限を超過した接続を切断する")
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


def _event_error(raw: dict[str, Any]) -> str | None:
    error = structure_error(raw)
    if error is not None:
        return error
    if not _id_matches(raw):
        return "id does not match the event"
    if not verify_signature_over_id(raw):
        return "signature verification failed"
    return None


def _without_extra_fields(event: dict[str, Any]) -> dict[str, Any]:
    return {name: event[name] for name in FIELDS}


class RefRelay:
    def __init__(self, settings: Settings) -> None:
        self.settings = settings
        self.store = Store(settings.relay_urls)
        self.connections: set[Connection] = set()

    def serve(self, listener: socket.socket) -> serve:
        return serve(
            self.handle,
            sock=listener,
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
        response = connection.respond(
            HTTPStatus.OK, json.dumps(relay_info(self.settings), ensure_ascii=False)
        )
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
        connection.send("AUTH", connection.challenge)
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
            "AUTH": self.on_auth,
            "NEG-OPEN": self.on_neg_open,
            "NEG-MSG": self.on_neg_msg,
            "NEG-CLOSE": self.on_neg_close,
        }.get(message[0])
        if handler is None:
            connection.send("NOTICE", "unsupported: unknown message type")
            return
        handler(connection, message[1:])

    def _read_event(
        self, connection: Connection, verb: str, arguments: list[Any]
    ) -> dict[str, Any] | None:
        if len(arguments) != 1 or not isinstance(arguments[0], dict):
            connection.send("NOTICE", f"invalid: {verb} takes one event object")
            return None
        raw = arguments[0]
        error = _event_error(raw)
        if error is None:
            return _without_extra_fields(raw)
        if _echoable(raw.get("id")):
            connection.send("OK", raw["id"], False, f"invalid: {error}")
        else:
            connection.send("NOTICE", f"invalid: {error}")
        return None

    def on_auth(self, connection: Connection, arguments: list[Any]) -> None:
        event = self._read_event(connection, "AUTH", arguments)
        if event is None:
            return
        error = auth_event_error(event, connection.challenge, self.settings.relay_urls, time.time())
        if error is not None:
            connection.send("OK", event["id"], False, f"invalid: {error}")
            return
        connection.pubkeys.add(event["pubkey"])
        connection.send("OK", event["id"], True, "")

    def on_event(self, connection: Connection, arguments: list[Any]) -> None:
        event = self._read_event(connection, "EVENT", arguments)
        if event is None:
            return
        if event["kind"] == KIND_CLIENT_AUTH:
            connection.send("OK", event["id"], False, "invalid: use AUTH to authenticate")
            return
        refusal = write_refusal(self.settings, event, connection.pubkeys)
        if refusal is not None:
            connection.send("OK", event["id"], False, refusal)
            return
        result = self.store.add(event, time.time())
        connection.send("OK", event["id"], result.accepted, result.message)
        if result.broadcast:
            self.broadcast(event)

    def broadcast(self, event: dict[str, Any]) -> None:
        for connection in list(self.connections):
            if not self._visible_to(connection)(event):
                continue
            for subscription_id, filters in connection.subscriptions.items():
                if any(matches(filter_, event) for filter_ in filters):
                    connection.send("EVENT", subscription_id, event)

    def _visible_to(self, connection: Connection) -> Callable[[dict[str, Any]], bool]:
        return lambda event: is_visible(self.settings, event, connection.pubkeys)

    def _parse_query(
        self, connection: Connection, verb: str, arguments: list[Any], refused_with: str = "CLOSED"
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
                filters = [parse_filter(raw) for raw in raw_filters]
            except FilterError as error:
                reason = str(error)
            else:
                reason = read_refusal(self.settings, filters, connection.pubkeys)
                if reason is None:
                    return subscription_id, filters
        connection.send(refused_with, subscription_id, reason)
        return None

    def on_req(self, connection: Connection, arguments: list[Any]) -> None:
        query = self._parse_query(connection, "REQ", arguments)
        if query is None:
            return
        subscription_id, filters = query
        for event in self.store.query(filters, time.time(), self._visible_to(connection)):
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
        count = self.store.count(filters, time.time(), self._visible_to(connection))
        connection.send("COUNT", query_id, {"count": count})

    def on_neg_open(self, connection: Connection, arguments: list[Any]) -> None:
        if len(arguments) != 3 or not isinstance(arguments[2], str):
            connection.send("NOTICE", "invalid: NEG-OPEN takes an id, a filter and a message")
            return
        if isinstance(arguments[0], str):
            connection.syncs.pop(arguments[0], None)
        query = self._parse_query(connection, "NEG-OPEN", arguments[:2], refused_with="NEG-ERR")
        if query is None:
            return
        sync_id, filters = query
        events = self.store.query(filters, time.time(), self._visible_to(connection))
        items = [item_of(event) for event in events if event["created_at"] != INFINITY]
        connection.syncs[sync_id] = NegentropyServer(items, self.settings.sync_frame_size_limit)
        self._answer_sync(connection, sync_id, arguments[2])

    def on_neg_msg(self, connection: Connection, arguments: list[Any]) -> None:
        if len(arguments) != 2 or not all(_echoable(argument) for argument in arguments):
            connection.send("NOTICE", "invalid: NEG-MSG takes an id and a message")
            return
        sync_id, message = arguments
        if sync_id not in connection.syncs:
            connection.send("NEG-ERR", sync_id, "closed: no sync is open with this id")
            return
        self._answer_sync(connection, sync_id, message)

    def _answer_sync(self, connection: Connection, sync_id: str, message: str) -> None:
        try:
            reply = connection.syncs[sync_id].respond(decode_hex(message))
        except NegentropyError as error:
            del connection.syncs[sync_id]
            connection.send("NEG-ERR", sync_id, f"invalid: {error}")
            return
        connection.send("NEG-MSG", sync_id, reply.hex())

    def on_neg_close(self, connection: Connection, arguments: list[Any]) -> None:
        if len(arguments) != 1 or not isinstance(arguments[0], str):
            connection.send("NOTICE", "invalid: NEG-CLOSE takes a sync id")
            return
        connection.syncs.pop(arguments[0], None)


def _own_urls(port: int) -> tuple[str, ...]:
    return tuple(f"ws://{host}:{port}" for host in (LISTEN_HOST, "localhost"))


async def run(port: int, settings: Settings) -> None:
    listener = socket.create_server((LISTEN_HOST, port))
    port = listener.getsockname()[1]
    relay = RefRelay(replace(settings, relay_urls=settings.relay_urls + _own_urls(port)))
    server: Server
    async with relay.serve(listener) as server:
        print(port, flush=True)
        await server.serve_forever()
