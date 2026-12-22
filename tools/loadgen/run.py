import asyncio
import json
import os
import secrets
import time
from collections import Counter
from dataclasses import asdict, dataclass, field
from typing import Any

from websockets.asyncio.client import ClientConnection, connect
from websockets.exceptions import ConnectionClosed, WebSocketException

from ..nostr.event import to_json
from .events import Prepared, Spec, prepare
from .stats import summarize_ms

FILTER_TYPES = ("authors", "kinds", "tags", "ids", "all", "mix")
IDS_PER_FILTER = 10


class SetupError(Exception):
    pass


@dataclass
class Config:
    url: str
    connections: int = 10
    subscriptions: int = 1
    filter: str = "authors"
    publishers: int = 2
    rate: float = 100.0
    duration: float = 10.0
    events: int = 20_000
    authors: int = 100
    tags: int = 100
    kinds: tuple[int, ...] = (1,)
    content_bytes: int = 200
    in_flight: int = 100
    drain_timeout: float = 5.0
    sign_processes: int = 0
    compression: bool = False


@dataclass
class Fanout:
    by_author: Counter = field(default_factory=Counter)
    by_kind: Counter = field(default_factory=Counter)
    by_tag: Counter = field(default_factory=Counter)
    by_id: Counter = field(default_factory=Counter)
    everything: int = 0

    def of(self, event: Prepared) -> int:
        return (
            self.by_author[event.pubkey]
            + self.by_kind[event.kind]
            + self.by_tag[event.tag]
            + self.by_id[event.id]
            + self.everything
        )


def build_filter(
    config: Config, spec: Spec, events: list[Prepared], index: int, fanout: Fanout
) -> dict[str, Any]:
    kind_of = config.filter
    if kind_of == "mix":
        kind_of = ("authors", "tags", "kinds")[index % 3]
    filter_: dict[str, Any] = {"limit": 0}
    match kind_of:
        case "authors":
            pubkey = spec.key(index % spec.authors).pubkey
            filter_["authors"] = [pubkey]
            fanout.by_author[pubkey] += 1
        case "kinds":
            kind = spec.kinds[index % len(spec.kinds)]
            filter_["kinds"] = [kind]
            fanout.by_kind[kind] += 1
        case "tags":
            tag = spec.tag(index % spec.tags)
            filter_["#t"] = [tag]
            fanout.by_tag[tag] += 1
        case "ids":
            chosen = [
                events[(index * IDS_PER_FILTER + i) % len(events)].id for i in range(IDS_PER_FILTER)
            ]
            filter_["ids"] = list(dict.fromkeys(chosen))
            fanout.by_id.update(filter_["ids"])
        case "all":
            filter_["kinds"] = list(spec.kinds)
            fanout.everything += 1
    return filter_


class Measurement:
    def __init__(self) -> None:
        self.sent_at: dict[str, float] = {}
        self.waiting: set[str] = set()
        self.accepted: list[str] = []
        self.rejected: Counter = Counter()
        self.delivered: Counter = Counter()
        self.seen: set[tuple[int, str, str]] = set()
        self.ok_latency: list[float] = []
        self.delivery_latency: list[float] = []
        self.send_lag: list[float] = []
        self.errors: Counter = Counter()
        self.duplicates = 0
        self.foreign = 0
        self.last_send = 0.0
        self.last_ok = 0.0
        self.last_delivery = 0.0


async def _open(config: Config) -> ClientConnection:
    try:
        return await connect(
            config.url,
            compression="deflate" if config.compression else None,
            max_size=16 * 1024 * 1024,
            proxy=None,
        )
    except (OSError, TimeoutError, WebSocketException) as error:
        raise SetupError(f"接続できない: {error}") from error


async def _subscribe(websocket: ClientConnection, filters: dict[str, dict[str, Any]]) -> None:
    for subscription_id, filter_ in filters.items():
        await websocket.send(to_json(["REQ", subscription_id, filter_]))
    waiting = set(filters)
    async with asyncio.timeout(30):
        while waiting:
            message = json.loads(await websocket.recv())
            if message[0] == "EOSE":
                waiting.discard(message[1])
            elif message[0] in ("CLOSED", "NOTICE"):
                raise SetupError(f"購読できない: {message}")


async def _read_subscriber(index: int, websocket: ClientConnection, m: Measurement) -> None:
    try:
        async for data in websocket:
            received = time.perf_counter()
            message = json.loads(data)
            if message[0] == "EVENT":
                event_id = message[2]["id"]
                sent = m.sent_at.get(event_id)
                if sent is None:
                    m.foreign += 1
                    continue
                key = (index, message[1], event_id)
                if key in m.seen:
                    m.duplicates += 1
                    continue
                m.seen.add(key)
                m.delivered[event_id] += 1
                m.delivery_latency.append(received - sent)
                m.last_delivery = received
            elif message[0] == "CLOSED":
                m.errors["closed"] += 1
            elif message[0] == "NOTICE":
                m.errors["notice"] += 1
    except ConnectionClosed:
        pass
    m.errors["connection"] += 1


async def _read_publisher(
    websocket: ClientConnection, window: asyncio.Semaphore, m: Measurement
) -> None:
    try:
        async for data in websocket:
            received = time.perf_counter()
            message = json.loads(data)
            if message[0] == "OK" and message[1] in m.waiting:
                m.waiting.remove(message[1])
                window.release()
                m.ok_latency.append(received - m.sent_at[message[1]])
                m.last_ok = received
                if message[2]:
                    m.accepted.append(message[1])
                else:
                    m.rejected[message[3].split(":", 1)[0]] += 1
            elif message[0] == "NOTICE":
                m.errors["notice"] += 1
    except ConnectionClosed:
        pass
    m.errors["connection"] += 1


async def _publish(
    websocket: ClientConnection,
    events: list[tuple[int, Prepared]],
    window: asyncio.Semaphore,
    start: float,
    config: Config,
    m: Measurement,
) -> None:
    deadline = start + config.duration
    for number, event in events:
        scheduled = start + number / config.rate if config.rate else None
        if scheduled is not None:
            await asyncio.sleep(max(0.0, scheduled - time.perf_counter()))
        try:
            async with asyncio.timeout(max(0.001, deadline - time.perf_counter()) + 1):
                await window.acquire()
        except TimeoutError:
            return
        now = time.perf_counter()
        if scheduled is None and now >= deadline:
            return
        if scheduled is not None:
            m.send_lag.append(max(0.0, now - scheduled))
        m.sent_at[event.id] = now
        m.waiting.add(event.id)
        m.last_send = now
        try:
            await websocket.send(event.message)
        except ConnectionClosed:
            return


async def _drain(config: Config, events: dict[str, Prepared], fanout: Fanout, m: Measurement):
    last_progress, since = None, time.perf_counter()
    while True:
        progress = (len(m.ok_latency), len(m.seen))
        if not m.waiting and all(m.delivered[i] >= fanout.of(events[i]) for i in m.accepted):
            return
        if progress != last_progress:
            last_progress, since = progress, time.perf_counter()
        elif time.perf_counter() - since >= config.drain_timeout:
            return
        await asyncio.sleep(0.05)


def _per_second(count: int, start: float, end: float) -> float:
    return round(count / (end - start), 1) if end > start else 0.0


async def run(config: Config) -> dict[str, Any]:
    spec = Spec(
        run_id=secrets.token_hex(6),
        authors=config.authors,
        tags=config.tags,
        kinds=config.kinds,
        content_bytes=config.content_bytes,
        created_at=int(time.time()),
    )
    count = int(config.rate * config.duration) if config.rate else config.events
    if count < 1:
        raise SetupError("送る件数が 0。rate と duration を確認する")
    prepare_started = time.perf_counter()
    prepared = prepare(spec, count, config.sign_processes or os.cpu_count() or 1)
    prepare_seconds = time.perf_counter() - prepare_started

    fanout = Fanout()
    m = Measurement()
    sockets: list[ClientConnection] = []
    readers: list[asyncio.Task] = []
    try:
        for index in range(config.connections):
            websocket = await _open(config)
            sockets.append(websocket)
            filters = {
                f"load-{n}": build_filter(
                    config, spec, prepared, index * config.subscriptions + n, fanout
                )
                for n in range(config.subscriptions)
            }
            await _subscribe(websocket, filters)
            readers.append(asyncio.create_task(_read_subscriber(index, websocket, m)))

        windows, publishers = [], []
        for _ in range(config.publishers):
            websocket = await _open(config)
            sockets.append(websocket)
            publishers.append(websocket)
            windows.append(asyncio.Semaphore(config.in_flight))
            readers.append(asyncio.create_task(_read_publisher(websocket, windows[-1], m)))

        numbered = list(enumerate(prepared))
        start = time.perf_counter()
        await asyncio.gather(
            *(
                _publish(ws, numbered[i :: config.publishers], windows[i], start, config, m)
                for i, ws in enumerate(publishers)
            )
        )
        by_id = {event.id: event for event in prepared}
        await _drain(config, by_id, fanout, m)
        elapsed = time.perf_counter() - start
    finally:
        for reader in readers:
            reader.cancel()
        await asyncio.gather(*readers, return_exceptions=True)
        await asyncio.gather(*(ws.close() for ws in sockets), return_exceptions=True)

    expected = sum(fanout.of(by_id[i]) for i in m.accepted)
    missing = sum(max(0, fanout.of(by_id[i]) - m.delivered[i]) for i in m.accepted)
    errors = {
        "rejected": sum(m.rejected.values()),
        "no_reply": len(m.waiting),
        "missing_deliveries": missing,
        "duplicate_deliveries": m.duplicates,
        "notice": m.errors["notice"],
        "closed": m.errors["closed"],
        "connection": m.errors["connection"],
    }
    return {
        "config": asdict(config),
        "prepare_s": round(prepare_seconds, 3),
        "elapsed_s": round(elapsed, 3),
        "events": {
            "prepared": len(prepared),
            "sent": len(m.sent_at),
            "accepted": len(m.accepted),
            "rejected": dict(m.rejected),
        },
        "deliveries": {"expected": expected, "received": len(m.seen), "foreign": m.foreign},
        "per_second": {
            "sent": _per_second(len(m.sent_at), start, m.last_send),
            "ok": _per_second(len(m.ok_latency), start, m.last_ok),
            "deliveries": _per_second(len(m.seen), start, m.last_delivery),
        },
        "latency_ms": {
            "ok": summarize_ms(m.ok_latency),
            "delivery": summarize_ms(m.delivery_latency),
        },
        "send_lag_ms": summarize_ms(m.send_lag),
        "errors": {"total": sum(errors.values()), **errors},
    }
