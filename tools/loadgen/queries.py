import asyncio
import contextlib
import itertools
import json
import math
import random
import time
from collections import Counter
from collections.abc import Iterable
from dataclasses import dataclass, field
from typing import Any

from websockets.asyncio.client import ClientConnection
from websockets.exceptions import ConnectionClosed

from ..nostr.event import to_json
from ..refrelay.filters import matches, parse_filter
from .dataset import Dataset
from .events import event_id
from .pacing import reserve_slot
from .stats import summarize_ms

QUERY_TYPES = ("author", "timeline", "tag", "ids", "range", "miss", "home", "latest")
DEFAULT_WEIGHTS = (
    ("author", 30.0),
    ("timeline", 25.0),
    ("tag", 15.0),
    ("ids", 15.0),
    ("range", 10.0),
    ("miss", 5.0),
)
AUTHOR_LIMIT = 20
TIMELINE_AUTHORS = (100, 500)
TIMELINE_LIMIT = 100
TAG_LIMIT = 100
IDS_PER_QUERY = (10, 100)
IDS_PER_MISS = 10
RANGE_LIMIT = 100
RANGE_PARTS = 100
HOME_AUTHORS = (100, 500)
HOME_LIMIT = 20
DEFAULT_HOME_WINDOW = 14400
ID_POOL_SIZE = 20_000
MAX_SAMPLES = 10_000
MAX_REASON_CHARS = 200
DRAIN_POLL_SECONDS = 0.01
EVENT_PREFIX = b'["EVENT","'


def parse_weights(text: str) -> tuple[tuple[str, float], ...]:
    if text == "mix":
        return DEFAULT_WEIGHTS
    weights: dict[str, float] = {}
    for part in text.split(","):
        name, separator, value = part.partition("=")
        if name not in QUERY_TYPES:
            raise ValueError(f"未知のクエリ種別: {name!r}")
        if name in weights:
            raise ValueError(f"クエリ種別が重複している: {name}")
        weight = float(value) if separator else 1.0
        if not 0 < weight < math.inf:
            raise ValueError(f"重みは 0 より大きい有限の数値を指定する: {part}")
        weights[name] = weight
    return tuple(weights.items())


@dataclass(frozen=True)
class Query:
    type: str
    filter: dict[str, Any]
    limit: int


@dataclass(frozen=True)
class QueryFactory:
    seed: int
    weights: tuple[tuple[str, float], ...]
    pubkeys: tuple[str, ...]
    tags: tuple[str, ...]
    kinds: tuple[int, ...]
    ids: tuple[str, ...]
    oldest: int
    newest: int
    home_window: int = DEFAULT_HOME_WINDOW

    @classmethod
    def from_dataset(
        cls,
        dataset: Dataset,
        weights: tuple[tuple[str, float], ...],
        seed: int,
        home_window: int = DEFAULT_HOME_WINDOW,
    ) -> "QueryFactory":
        spec = dataset.spec()
        numbers: Iterable[int] = ()
        if any(name == "ids" for name, _ in weights):
            chooser = random.Random(f"{seed}-id-pool")
            numbers = chooser.sample(range(dataset.events), min(ID_POOL_SIZE, dataset.events))
        return cls(
            seed=seed,
            weights=weights,
            pubkeys=tuple(spec.key(index).pubkey for index in range(dataset.authors)),
            tags=tuple(spec.tag(index) for index in range(dataset.tags)),
            kinds=dataset.kinds,
            ids=tuple(event_id(spec, number) for number in numbers),
            oldest=max(0, dataset.created_at - dataset.created_at_spread),
            newest=dataset.created_at,
            home_window=home_window,
        )

    def build(self, number: int) -> Query:
        rng = random.Random(f"{self.seed}-query-{number}")
        names = [name for name, _ in self.weights]
        kind_of = rng.choices(names, weights=[weight for _, weight in self.weights])[0]
        match kind_of:
            case "author":
                filter_ = {"authors": [rng.choice(self.pubkeys)], "limit": AUTHOR_LIMIT}
            case "timeline":
                authors = min(len(self.pubkeys), rng.randint(*TIMELINE_AUTHORS))
                filter_ = {
                    "authors": rng.sample(self.pubkeys, authors),
                    "kinds": [rng.choice(self.kinds)],
                    "limit": TIMELINE_LIMIT,
                }
            case "tag":
                filter_ = {"#t": [rng.choice(self.tags)], "limit": TAG_LIMIT}
            case "ids":
                count = min(len(self.ids), rng.randint(*IDS_PER_QUERY))
                filter_ = {"ids": rng.sample(self.ids, count)}
            case "range":
                width = max(1, (self.newest - self.oldest) // RANGE_PARTS)
                since = rng.randint(self.oldest, max(self.oldest, self.newest - width))
                filter_ = {
                    "kinds": [rng.choice(self.kinds)],
                    "since": since,
                    "until": since + width,
                    "limit": RANGE_LIMIT,
                }
            case "miss":
                if rng.getrandbits(1):
                    filter_ = {"authors": [_random_hex(rng)], "limit": AUTHOR_LIMIT}
                else:
                    filter_ = {"ids": [_random_hex(rng) for _ in range(IDS_PER_MISS)]}
            case "home":
                authors = min(len(self.pubkeys), rng.randint(*HOME_AUTHORS))
                filter_ = {
                    "authors": rng.sample(self.pubkeys, authors),
                    "kinds": sorted(set(self.kinds)),
                    "limit": HOME_LIMIT,
                    "since": max(0, self.newest - self.home_window),
                }
            case "latest":
                filter_ = {"authors": [rng.choice(self.pubkeys)], "limit": 1}
        limit = filter_.get("limit", len(filter_.get("ids", ())))
        return Query(kind_of, filter_, limit)


def _random_hex(rng: random.Random) -> str:
    return f"{rng.getrandbits(256):064x}"


@dataclass
class TypeStats:
    sent: int = 0
    eose: int = 0
    closed: int = 0
    empty: int = 0
    events: int = 0
    bytes: int = 0
    eose_latency: list[float] = field(default_factory=list)
    first_event_latency: list[float] = field(default_factory=list)

    def add(self, other: "TypeStats") -> None:
        self.sent += other.sent
        self.eose += other.eose
        self.closed += other.closed
        self.empty += other.empty
        self.events += other.events
        self.bytes += other.bytes
        self.eose_latency.extend(other.eose_latency)
        self.first_event_latency.extend(other.first_event_latency)


@dataclass
class QueryStats:
    types: dict[str, TypeStats] = field(default_factory=dict)
    send_lag: list[float] = field(default_factory=list)
    closed_reasons: Counter = field(default_factory=Counter)
    notice_reasons: Counter = field(default_factory=Counter)
    unanswered: int = 0
    live_events: int = 0
    over_limit: int = 0
    checked: int = 0
    mismatched: int = 0
    last_response: float = 0.0

    def of_type(self, name: str) -> TypeStats:
        return self.types.setdefault(name, TypeStats())

    def total(self) -> TypeStats:
        total = TypeStats()
        for stats in self.types.values():
            total.add(stats)
        return total

    def add(self, other: "QueryStats") -> None:
        for name, stats in other.types.items():
            self.of_type(name).add(stats)
        self.send_lag.extend(other.send_lag)
        self.closed_reasons.update(other.closed_reasons)
        self.notice_reasons.update(other.notice_reasons)
        self.unanswered += other.unanswered
        self.live_events += other.live_events
        self.over_limit += other.over_limit
        self.checked += other.checked
        self.mismatched += other.mismatched
        self.last_response = max(self.last_response, other.last_response)


class Sampler:
    def __init__(self, interval: int, capacity: int = MAX_SAMPLES) -> None:
        self.interval = interval
        self.capacity = capacity
        self.offered = 0
        self.samples: list[tuple[dict[str, Any], bytes]] = []

    def offer(self, filter_: dict[str, Any], data: bytes) -> None:
        if not self.interval:
            return
        if self.offered % self.interval == 0 and len(self.samples) < self.capacity:
            self.samples.append((filter_, data))
        self.offered += 1

    def verify(self) -> tuple[int, int]:
        parsed = {}
        mismatched = 0
        for filter_, data in self.samples:
            try:
                if id(filter_) not in parsed:
                    parsed[id(filter_)] = parse_filter(filter_)
                matched = matches(parsed[id(filter_)], json.loads(data)[2])
            except (ValueError, LookupError, TypeError):
                matched = False
            mismatched += not matched
        return len(self.samples), mismatched


@dataclass(frozen=True)
class Pace:
    rate: float
    duration: float
    counted: bool
    patience: float


def total_queries(rate: float, duration: float, count: int) -> int | None:
    if count:
        return count
    if rate:
        return int(rate * duration)
    return None


def numbers_of_connection(connection: int, connections: int, total: int | None) -> Iterable[int]:
    if total is None:
        return itertools.count(connection, connections)
    return range(connection, total, connections)


@dataclass
class _Open:
    query: Query
    stats: TypeStats
    sent_at: float
    events: int = 0


class Querier:
    def __init__(
        self,
        websocket: ClientConnection,
        factory: QueryFactory,
        in_flight: int,
        stats: QueryStats,
        errors: Counter,
        sampler: Sampler,
    ) -> None:
        self._websocket = websocket
        self._factory = factory
        self._stats = stats
        self._errors = errors
        self._sampler = sampler
        self._slots = asyncio.Semaphore(in_flight)
        self._open: dict[str, _Open] = {}
        self._finished: asyncio.Queue[str] = asyncio.Queue()
        self._progressed = 0.0
        self._lost = False
        self.tasks = [
            asyncio.create_task(self._read()),
            asyncio.create_task(self._close_finished()),
        ]

    async def run(self, numbers: Iterable[int], start: float, pace: Pace) -> None:
        await self._send_all(numbers, start, pace)
        await self._drain(pace.patience)

    async def _send_all(self, numbers: Iterable[int], start: float, pace: Pace) -> None:
        deadline = start + pace.duration
        for number in numbers:
            scheduled = start + number / pace.rate if pace.rate else None
            if scheduled is not None:
                await asyncio.sleep(max(0.0, scheduled - time.perf_counter()))
            give_up_at = time.perf_counter() + pace.patience if pace.counted else deadline
            if not await reserve_slot(self._slots, give_up_at) or self._lost:
                return
            now = time.perf_counter()
            if not pace.counted and scheduled is None and now >= deadline:
                return
            if scheduled is not None:
                self._stats.send_lag.append(max(0.0, now - scheduled))
            query = self._factory.build(number)
            subscription = f"q{number}"
            message = to_json(["REQ", subscription, query.filter])
            stats = self._stats.of_type(query.type)
            stats.sent += 1
            self._open[subscription] = _Open(query, stats, time.perf_counter())
            try:
                await self._websocket.send(message)
            except ConnectionClosed:
                return

    async def _drain(self, timeout: float) -> None:
        since = time.perf_counter()
        while self._open or not self._finished.empty():
            if time.perf_counter() - max(since, self._progressed) >= timeout:
                break
            await asyncio.sleep(DRAIN_POLL_SECONDS)
        self._stats.unanswered += len(self._open)
        self._open.clear()

    async def _read(self) -> None:
        try:
            while True:
                data = await self._websocket.recv(decode=False)
                self._dispatch(data, time.perf_counter())
        except ConnectionClosed:
            pass
        self._errors["connection"] += 1
        self._abandon()

    async def _close_finished(self) -> None:
        while True:
            subscription = await self._finished.get()
            with contextlib.suppress(ConnectionClosed):
                await self._websocket.send(to_json(["CLOSE", subscription]))
            self._slots.release()

    def _abandon(self) -> None:
        self._lost = True
        self._stats.unanswered += len(self._open)
        for _ in self._open:
            self._slots.release()
        self._open.clear()

    def _dispatch(self, data: bytes, received: float) -> None:
        if data.startswith(EVENT_PREFIX):
            end = data.find(b'"', len(EVENT_PREFIX))
            self._on_event(data[len(EVENT_PREFIX) : end].decode(), data, received)
            return
        match json.loads(data):
            case ["EVENT", str(subscription), *_]:
                self._on_event(subscription, data, received)
            case ["EOSE", str(subscription), *_]:
                self._on_eose(subscription, received)
            case ["CLOSED", str(subscription), *rest]:
                self._on_closed(subscription, rest[0] if rest else "", received)
            case ["NOTICE", reason, *_]:
                self._errors["notice"] += 1
                self._stats.notice_reasons[str(reason)[:MAX_REASON_CHARS]] += 1

    def _on_event(self, subscription: str, data: bytes, received: float) -> None:
        entry = self._open.get(subscription)
        if entry is None:
            self._stats.live_events += 1
            return
        self._progressed = received
        if entry.events == 0:
            entry.stats.first_event_latency.append(received - entry.sent_at)
        entry.events += 1
        entry.stats.events += 1
        entry.stats.bytes += len(data)
        self._sampler.offer(entry.query.filter, data)

    def _on_eose(self, subscription: str, received: float) -> None:
        entry = self._open.pop(subscription, None)
        if entry is None:
            return
        entry.stats.eose += 1
        entry.stats.eose_latency.append(received - entry.sent_at)
        entry.stats.empty += entry.events == 0
        self._account(entry, received)
        self._finished.put_nowait(subscription)

    def _on_closed(self, subscription: str, reason: object, received: float) -> None:
        self._errors["closed"] += 1
        self._stats.closed_reasons[str(reason)[:MAX_REASON_CHARS]] += 1
        entry = self._open.pop(subscription, None)
        if entry is None:
            return
        entry.stats.closed += 1
        self._account(entry, received)
        self._slots.release()

    def _account(self, entry: _Open, received: float) -> None:
        self._stats.over_limit += entry.events > entry.query.limit
        self._stats.last_response = received
        self._progressed = received


def _per_second(count: int, start: float, end: float) -> float:
    return round(count / (end - start), 1) if end > start else 0.0


def build_query_report(stats: QueryStats, started: float) -> dict[str, Any]:
    total = stats.total()
    end = stats.last_response
    return {
        "sent": total.sent,
        "eose": total.eose,
        "closed": total.closed,
        "unanswered": stats.unanswered,
        "events": total.events,
        "bytes": total.bytes,
        "live_events": stats.live_events,
        "checked": stats.checked,
        "mismatched": stats.mismatched,
        "over_limit": stats.over_limit,
        "per_second": {
            "queries": _per_second(total.eose, started, end),
            "events": _per_second(total.events, started, end),
            "bytes": _per_second(total.bytes, started, end),
        },
        "latency_ms": {
            "eose": summarize_ms(total.eose_latency),
            "first_event": summarize_ms(total.first_event_latency),
        },
        "send_lag_ms": summarize_ms(stats.send_lag),
        "closed_reasons": dict(stats.closed_reasons),
        "notice_reasons": dict(stats.notice_reasons),
        "types": {
            name: {
                "sent": each.sent,
                "eose": each.eose,
                "closed": each.closed,
                "empty": each.empty,
                "events": each.events,
                "bytes": each.bytes,
                "latency_ms": {
                    "eose": summarize_ms(each.eose_latency),
                    "first_event": summarize_ms(each.first_event_latency),
                },
            }
            for name, each in sorted(
                stats.types.items(), key=lambda item: QUERY_TYPES.index(item[0])
            )
        },
    }
