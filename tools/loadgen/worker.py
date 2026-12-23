import asyncio
import json
import time
from collections import Counter
from collections.abc import Callable
from dataclasses import dataclass, field, replace
from typing import Any, Protocol

from websockets.asyncio.client import ClientConnection
from websockets.exceptions import ConnectionClosed, WebSocketException

from ..nostr.client import open_websocket
from ..nostr.event import to_json
from .errors import SetupError
from .events import Prepared, Spec
from .pacing import reserve_slot
from .queries import (
    DEFAULT_HOME_WINDOW,
    Pace,
    Querier,
    QueryFactory,
    QueryStats,
    Sampler,
    numbers_of_connection,
    total_queries,
)

FILTER_TYPES = ("authors", "kinds", "tags", "ids", "all", "mix")
IDS_PER_FILTER = 10
DRAIN_POLL_SECONDS = 0.05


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
    processes: int = 1
    unix_socket: str | None = None
    created_at_spread: int = 0
    created_at_order: str = "random"
    fill: bool = False
    dataset: str | None = None
    queries: tuple[tuple[str, float], ...] | None = None
    with_publish: bool = False
    query_connections: int = 10
    query_rate: float = 100.0
    query_in_flight: int = 1
    query_count: int = 0
    query_sample: int = 100
    query_seed: int = 0
    home_window: int = DEFAULT_HOME_WINDOW

    @property
    def publishing(self) -> bool:
        return self.queries is None or self.with_publish

    @property
    def subscriber_connections(self) -> int:
        return self.connections if self.publishing and not self.fill else 0

    @property
    def publisher_connections(self) -> int:
        return self.publishers if self.publishing else 0

    @property
    def querier_connections(self) -> int:
        return 0 if self.queries is None else self.query_connections


@dataclass(frozen=True)
class Shard:
    index: int
    count: int

    def subscribers(self, config: Config) -> range:
        return range(self.index, config.subscriber_connections, self.count)

    def publishers(self, config: Config) -> range:
        return range(self.index, config.publisher_connections, self.count)

    def queriers(self, config: Config) -> range:
        return range(self.index, config.querier_connections, self.count)


def split(config: Config) -> list[Shard]:
    connections = max(
        config.subscriber_connections,
        config.publisher_connections,
        config.querier_connections,
    )
    count = max(1, min(config.processes, connections))
    return [Shard(index, count) for index in range(count)]


def numbers_of_publisher(config: Config, publisher: int, total: int) -> range:
    return range(publisher, total, config.publishers)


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

    def add(self, other: "Fanout") -> None:
        self.by_author.update(other.by_author)
        self.by_kind.update(other.by_kind)
        self.by_tag.update(other.by_tag)
        self.by_id.update(other.by_id)
        self.everything += other.everything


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


@dataclass
class Measurement:
    fanout: Fanout = field(default_factory=Fanout)
    sent_at: dict[int, float] = field(default_factory=dict)
    waiting: set[str] = field(default_factory=set)
    accepted: list[int] = field(default_factory=list)
    rejected: Counter = field(default_factory=Counter)
    delivered: Counter = field(default_factory=Counter)
    seen: set[tuple[int, str, int]] = field(default_factory=set)
    deliveries: list[tuple[int, float]] = field(default_factory=list)
    ok_latency: list[float] = field(default_factory=list)
    send_lag: list[float] = field(default_factory=list)
    errors: Counter = field(default_factory=Counter)
    duplicates: int = 0
    foreign: int = 0
    started: float = 0.0
    finished: float = 0.0
    last_send: float = 0.0
    last_ok: float = 0.0
    last_delivery: float = 0.0
    queries: QueryStats = field(default_factory=QueryStats)

    def without_working_state(self) -> "Measurement":
        return replace(self, delivered=Counter(), seen=set())


def merge(parts: list[Measurement]) -> Measurement:
    total = Measurement(started=min(part.started for part in parts))
    for part in parts:
        total.fanout.add(part.fanout)
        total.sent_at.update(part.sent_at)
        total.waiting.update(part.waiting)
        total.accepted.extend(part.accepted)
        total.rejected.update(part.rejected)
        total.deliveries.extend(part.deliveries)
        total.ok_latency.extend(part.ok_latency)
        total.send_lag.extend(part.send_lag)
        total.errors.update(part.errors)
        total.duplicates += part.duplicates
        total.foreign += part.foreign
        total.finished = max(total.finished, part.finished)
        total.last_send = max(total.last_send, part.last_send)
        total.last_ok = max(total.last_ok, part.last_ok)
        total.last_delivery = max(total.last_delivery, part.last_delivery)
        total.queries.add(part.queries)
    return total


async def open_relay(config: Config) -> ClientConnection:
    try:
        return await open_websocket(
            config.url,
            config.unix_socket,
            compression="deflate" if config.compression else None,
            max_size=16 * 1024 * 1024,
            proxy=None,
        )
    except (OSError, TimeoutError, WebSocketException) as error:
        raise SetupError(f"接続に失敗した: {error}") from error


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
                raise SetupError(f"購読リクエストに失敗した: {message}")


async def _read_subscriber(
    connection: int, websocket: ClientConnection, numbers: dict[str, int], m: Measurement
) -> None:
    try:
        async for data in websocket:
            received = time.perf_counter()
            message = json.loads(data)
            if message[0] == "EVENT":
                number = numbers.get(message[2]["id"])
                if number is None:
                    m.foreign += 1
                    continue
                key = (connection, message[1], number)
                if key in m.seen:
                    m.duplicates += 1
                    continue
                m.seen.add(key)
                m.delivered[number] += 1
                m.deliveries.append((number, received))
                m.last_delivery = received
            elif message[0] == "CLOSED":
                m.errors["closed"] += 1
            elif message[0] == "NOTICE":
                m.errors["notice"] += 1
    except ConnectionClosed:
        pass
    m.errors["connection"] += 1


async def _read_publisher(
    websocket: ClientConnection,
    window: asyncio.Semaphore,
    numbers: dict[str, int],
    m: Measurement,
) -> None:
    try:
        async for data in websocket:
            received = time.perf_counter()
            message = json.loads(data)
            if message[0] == "OK" and message[1] in m.waiting:
                m.waiting.remove(message[1])
                window.release()
                number = numbers[message[1]]
                m.ok_latency.append(received - m.sent_at[number])
                m.last_ok = received
                if message[2]:
                    m.accepted.append(number)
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
        if not await reserve_slot(window, deadline):
            return
        now = time.perf_counter()
        if scheduled is None and now >= deadline:
            return
        if scheduled is not None:
            m.send_lag.append(max(0.0, now - scheduled))
        m.sent_at[number] = now
        m.waiting.add(event.id)
        m.last_send = now
        try:
            await websocket.send(event.message)
        except ConnectionClosed:
            return


async def drain(m: Measurement, timeout: float, done: Callable[[], bool]) -> None:
    last_progress, since = None, time.perf_counter()
    while True:
        progress = (len(m.ok_latency), len(m.seen))
        if done():
            return
        if progress != last_progress:
            last_progress, since = progress, time.perf_counter()
        elif time.perf_counter() - since >= timeout:
            return
        await asyncio.sleep(DRAIN_POLL_SECONDS)


class Coordinator(Protocol):
    async def start(self) -> float: ...

    async def settle(
        self, m: Measurement, timeout: float, delivered_all: Callable[[list[int]], bool]
    ) -> None: ...


class Solo:
    async def start(self) -> float:
        return time.perf_counter()

    async def settle(
        self, m: Measurement, timeout: float, delivered_all: Callable[[list[int]], bool]
    ) -> None:
        await drain(m, timeout, lambda: not m.waiting and delivered_all(m.accepted))


async def measure(
    config: Config,
    spec: Spec | None,
    events: list[Prepared],
    shard: Shard,
    coordinator: Coordinator,
    factory: QueryFactory | None = None,
) -> Measurement:
    m = Measurement()
    sampler = Sampler(config.query_sample)
    numbers = {event.id: number for number, event in enumerate(events)}
    sockets: list[ClientConnection] = []
    readers: list[asyncio.Task] = []
    try:
        for connection in shard.subscribers(config):
            websocket = await open_relay(config)
            sockets.append(websocket)
            filters = {
                f"load-{n}": build_filter(
                    config, spec, events, connection * config.subscriptions + n, m.fanout
                )
                for n in range(config.subscriptions)
            }
            await _subscribe(websocket, filters)
            readers.append(asyncio.create_task(_read_subscriber(connection, websocket, numbers, m)))

        publishers = []
        for publisher in shard.publishers(config):
            websocket = await open_relay(config)
            sockets.append(websocket)
            window = asyncio.Semaphore(config.in_flight)
            readers.append(asyncio.create_task(_read_publisher(websocket, window, numbers, m)))
            own = [(n, events[n]) for n in numbers_of_publisher(config, publisher, len(events))]
            publishers.append((websocket, own, window))

        queriers: list[tuple[int, Querier]] = []
        for connection in shard.queriers(config):
            websocket = await open_relay(config)
            sockets.append(websocket)
            querier = Querier(
                websocket, factory, config.query_in_flight, m.queries, m.errors, sampler
            )
            readers.extend(querier.tasks)
            queriers.append((connection, querier))

        m.started = await coordinator.start()
        await asyncio.sleep(max(0.0, m.started - time.perf_counter()))
        total = total_queries(config.query_rate, config.duration, config.query_count)
        pace = Pace(
            rate=config.query_rate,
            duration=config.duration,
            counted=config.query_count > 0,
            patience=config.drain_timeout,
        )
        await asyncio.gather(
            *(
                _publish(websocket, own, window, m.started, config, m)
                for websocket, own, window in publishers
            ),
            *(
                querier.run(
                    numbers_of_connection(connection, config.query_connections, total),
                    m.started,
                    pace,
                )
                for connection, querier in queriers
            ),
        )
        await coordinator.settle(
            m,
            config.drain_timeout,
            lambda accepted: all(m.delivered[n] >= m.fanout.of(events[n]) for n in accepted),
        )
        m.finished = time.perf_counter()
        m.queries.checked, m.queries.mismatched = sampler.verify()
    finally:
        for reader in readers:
            reader.cancel()
        await asyncio.gather(*readers, return_exceptions=True)
        await asyncio.gather(*(ws.close() for ws in sockets), return_exceptions=True)
    return m
