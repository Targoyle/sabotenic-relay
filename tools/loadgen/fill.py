import asyncio
import contextlib
import itertools
import json
import time
from array import array
from collections import Counter, deque
from collections.abc import AsyncIterator, Iterable, Iterator
from concurrent.futures import ProcessPoolExecutor
from dataclasses import asdict, dataclass, field
from typing import Any

from websockets.asyncio.client import ClientConnection
from websockets.exceptions import ConnectionClosed

from .events import PARALLEL_SIGNING_THRESHOLD, Prepared, Spec, build_events
from .pacing import reserve_slot
from .stats import summarize_ms
from .worker import DRAIN_POLL_SECONDS, Config, Coordinator, Shard, open_relay

POOL_CHUNK_SIZE = 1000
INLINE_CHUNK_SIZE = 200

Signed = list[tuple[int, Prepared]]


@dataclass
class FillStats:
    sent: int = 0
    accepted: int = 0
    rejected: Counter = field(default_factory=Counter)
    ok_latency: array = field(default_factory=lambda: array("d"))
    errors: Counter = field(default_factory=Counter)
    unanswered: int = 0
    started: float = 0.0
    finished: float = 0.0
    last_send: float = 0.0
    last_ok: float = 0.0

    def add(self, other: "FillStats") -> None:
        self.sent += other.sent
        self.accepted += other.accepted
        self.rejected.update(other.rejected)
        self.ok_latency.extend(other.ok_latency)
        self.errors.update(other.errors)
        self.unanswered += other.unanswered
        self.finished = max(self.finished, other.finished)
        self.last_send = max(self.last_send, other.last_send)
        self.last_ok = max(self.last_ok, other.last_ok)


def merge_fill(parts: list[FillStats]) -> FillStats:
    total = FillStats(started=min(part.started for part in parts))
    for part in parts:
        total.add(part)
    return total


def numbers_of_shard(config: Config, shard: Shard, count: int) -> Iterator[int]:
    own = shard.publishers(config)
    for base in range(0, count, config.publishers):
        for publisher in own:
            if base + publisher < count:
                yield base + publisher


async def signed_inline(spec: Spec, numbers: Iterable[int]) -> AsyncIterator[Signed]:
    for chunk in itertools.batched(numbers, INLINE_CHUNK_SIZE):
        yield list(zip(chunk, build_events(spec, chunk), strict=True))
        await asyncio.sleep(0)


async def signed_in_pool(spec: Spec, count: int, processes: int) -> AsyncIterator[Signed]:
    chunks = (
        range(start, min(start + POOL_CHUNK_SIZE, count))
        for start in range(0, count, POOL_CHUNK_SIZE)
    )
    pool = ProcessPoolExecutor(max_workers=processes)
    try:
        pending = deque(
            (chunk, pool.submit(build_events, spec, chunk))
            for chunk in itertools.islice(chunks, processes + 2)
        )
        while pending:
            chunk, future = pending.popleft()
            events = await asyncio.wrap_future(future)
            pending.extend(
                (following, pool.submit(build_events, spec, following))
                for following in itertools.islice(chunks, 1)
            )
            yield list(zip(chunk, events, strict=True))
    finally:
        pool.shutdown(cancel_futures=True)


def signed_events(
    config: Config, spec: Spec, count: int, shard: Shard, sign_processes: int
) -> AsyncIterator[Signed]:
    if shard.count > 1:
        return signed_inline(spec, numbers_of_shard(config, shard, count))
    if sign_processes <= 1 or count < PARALLEL_SIGNING_THRESHOLD:
        return signed_inline(spec, range(count))
    return signed_in_pool(spec, count, sign_processes)


@dataclass
class _Publisher:
    websocket: ClientConnection
    window: asyncio.Semaphore
    waiting: dict[str, float] = field(default_factory=dict)


async def _read_replies(publisher: _Publisher, stats: FillStats) -> None:
    try:
        async for data in publisher.websocket:
            received = time.perf_counter()
            message = json.loads(data)
            if message[0] == "OK" and message[1] in publisher.waiting:
                stats.ok_latency.append(received - publisher.waiting.pop(message[1]))
                publisher.window.release()
                stats.last_ok = received
                if message[2]:
                    stats.accepted += 1
                else:
                    stats.rejected[message[3].split(":", 1)[0]] += 1
            elif message[0] == "NOTICE":
                stats.errors["notice"] += 1
    except ConnectionClosed:
        pass
    stats.errors["connection"] += 1


async def _send(
    config: Config,
    chunks: AsyncIterator[Signed],
    publishers: dict[int, _Publisher],
    stats: FillStats,
) -> None:
    async for chunk in chunks:
        for number, event in chunk:
            publisher = publishers[number % config.publishers]
            give_up_at = time.perf_counter() + config.drain_timeout
            if not await reserve_slot(publisher.window, give_up_at):
                return
            now = time.perf_counter()
            publisher.waiting[event.id] = now
            try:
                await publisher.websocket.send(event.message)
            except ConnectionClosed:
                return
            stats.sent += 1
            stats.last_send = now


async def _drain(publishers: Iterable[_Publisher], stats: FillStats, timeout: float) -> None:
    last_progress, since = None, time.perf_counter()
    while any(publisher.waiting for publisher in publishers):
        if len(stats.ok_latency) != last_progress:
            last_progress, since = len(stats.ok_latency), time.perf_counter()
        elif time.perf_counter() - since >= timeout:
            break
        await asyncio.sleep(DRAIN_POLL_SECONDS)
    stats.unanswered = sum(len(publisher.waiting) for publisher in publishers)


async def fill_shard(
    config: Config,
    spec: Spec,
    count: int,
    shard: Shard,
    coordinator: Coordinator,
    sign_processes: int,
) -> FillStats:
    stats = FillStats()
    publishers: dict[int, _Publisher] = {}
    readers: list[asyncio.Task] = []
    try:
        for number in shard.publishers(config):
            websocket = await open_relay(config)
            publisher = _Publisher(websocket, asyncio.Semaphore(config.in_flight))
            publishers[number] = publisher
            readers.append(asyncio.create_task(_read_replies(publisher, stats)))
        stats.started = await coordinator.start()
        await asyncio.sleep(max(0.0, stats.started - time.perf_counter()))
        source = signed_events(config, spec, count, shard, sign_processes)
        async with contextlib.aclosing(source) as chunks:
            await _send(config, chunks, publishers, stats)
        await _drain(publishers.values(), stats, config.drain_timeout)
        stats.finished = time.perf_counter()
    finally:
        for reader in readers:
            reader.cancel()
        await asyncio.gather(*readers, return_exceptions=True)
        await asyncio.gather(
            *(p.websocket.close() for p in publishers.values()), return_exceptions=True
        )
    return stats


def _per_second(count: int, start: float, end: float) -> float:
    return round(count / (end - start), 1) if end > start else 0.0


def build_fill_report(
    config: Config, count: int, processes: int, total: FillStats
) -> dict[str, Any]:
    errors = {
        "rejected": sum(total.rejected.values()),
        "no_reply": total.unanswered,
        "unsent": count - total.sent,
        "notice": total.errors["notice"],
        "closed": 0,
        "connection": total.errors["connection"],
    }
    return {
        "config": asdict(config),
        "processes": processes,
        "prepare_s": 0.0,
        "elapsed_s": round(total.finished - total.started, 3),
        "events": {
            "prepared": count,
            "sent": total.sent,
            "accepted": total.accepted,
            "rejected": dict(total.rejected),
        },
        "deliveries": {"expected": 0, "received": 0, "foreign": 0},
        "per_second": {
            "sent": _per_second(total.sent, total.started, total.last_send),
            "ok": _per_second(len(total.ok_latency), total.started, total.last_ok),
            "deliveries": 0.0,
        },
        "latency_ms": {"ok": summarize_ms(total.ok_latency), "delivery": summarize_ms([])},
        "send_lag_ms": summarize_ms([]),
        "errors": {"total": sum(errors.values()), **errors},
    }
