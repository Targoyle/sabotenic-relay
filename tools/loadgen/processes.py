import asyncio
import multiprocessing
import sys
import time
from collections.abc import Callable
from dataclasses import dataclass, replace
from multiprocessing.connection import Connection
from multiprocessing.context import SpawnContext
from typing import Any

from .events import Prepared, Spec
from .fill import FillStats, fill_shard
from .queries import QueryFactory
from .worker import Config, Measurement, SetupError, Shard, drain, measure

START_LEAD_SECONDS = 0.2
POLL_SECONDS = 0.01
EXIT_TIMEOUT_SECONDS = 10.0


@dataclass
class Plan:
    config: Config
    spec: Spec | None
    events: list[Prepared]
    shard: Shard
    factory: QueryFactory | None = None


@dataclass
class FillPlan:
    config: Config
    spec: Spec
    count: int
    shard: Shard


class PipeCoordinator:
    def __init__(self, pipe: Connection) -> None:
        self._pipe = pipe

    async def start(self) -> float:
        self._pipe.send(("ready", None))
        return await self._receive("start")

    async def settle(
        self, m: Measurement, timeout: float, delivered_all: Callable[[list[int]], bool]
    ) -> None:
        await drain(m, timeout, lambda: not m.waiting)
        self._pipe.send(("published", m.accepted))
        accepted = await self._receive("accepted")
        await drain(m, timeout, lambda: delivered_all(accepted))

    async def _receive(self, expected: str) -> Any:
        while not self._pipe.poll():
            await asyncio.sleep(POLL_SECONDS)
        kind, value = self._pipe.recv()
        if kind != expected:
            raise RuntimeError(f"親プロセスから {expected} ではなく {kind} を受信した")
        return value


def _report_to_parent(pipe: Connection, work: Callable[[], Any]) -> None:
    try:
        result = work()
    except SetupError as error:
        pipe.send(("failed", str(error)))
        sys.exit(1)
    pipe.send(("done", result))


def child_main(plan: Plan, pipe: Connection) -> None:
    def work() -> Measurement:
        coordinator = PipeCoordinator(pipe)
        measurement = asyncio.run(
            measure(plan.config, plan.spec, plan.events, plan.shard, coordinator, plan.factory)
        )
        return measurement.without_working_state()

    _report_to_parent(pipe, work)


def fill_child_main(plan: FillPlan, pipe: Connection) -> None:
    def work() -> FillStats:
        coordinator = PipeCoordinator(pipe)
        return asyncio.run(
            fill_shard(plan.config, plan.spec, plan.count, plan.shard, coordinator, 1)
        )

    _report_to_parent(pipe, work)


class _Child:
    def __init__(
        self,
        context: SpawnContext,
        target: Callable[[Any, Connection], None],
        plan: Plan | FillPlan,
    ) -> None:
        self.index = plan.shard.index
        self.pipe, child_pipe = context.Pipe()
        self.process = context.Process(target=target, args=(plan, child_pipe), daemon=True)
        self.process.start()
        child_pipe.close()

    def receive(self) -> tuple[str, Any] | None:
        try:
            if self.pipe.poll():
                return self.pipe.recv()
            if self.process.is_alive() or self.pipe.poll():
                return None
        except (EOFError, OSError):
            pass
        self.process.join(EXIT_TIMEOUT_SECONDS)
        raise SetupError(
            f"子プロセス {self.index} が途中で終了した（終了コード {self.process.exitcode}）"
        )

    def send(self, kind: str, value: Any) -> None:
        try:
            self.pipe.send((kind, value))
        except OSError as error:
            raise SetupError(f"子プロセス {self.index} への送信に失敗した: {error}") from error


async def _collect(children: list[_Child], expected: str) -> list[Any]:
    values: dict[int, Any] = {}
    while len(values) < len(children):
        for child in children:
            if expected == "done" and child.index in values:
                continue
            message = child.receive()
            if message is None:
                continue
            kind, value = message
            if kind == "failed":
                raise SetupError(f"子プロセス {child.index} の処理に失敗した: {value}")
            if kind != expected:
                raise SetupError(
                    f"子プロセス {child.index} から {expected} ではなく {kind} を受信した"
                )
            values[child.index] = value
        await asyncio.sleep(POLL_SECONDS)
    return [values[child.index] for child in children]


def _stop(children: list[_Child], wait_for_exit: bool) -> None:
    if wait_for_exit:
        for child in children:
            child.process.join(EXIT_TIMEOUT_SECONDS)
    for child in children:
        if child.process.is_alive():
            child.process.terminate()
    for child in children:
        child.process.join(EXIT_TIMEOUT_SECONDS)
        if child.process.is_alive():
            child.process.kill()
            child.process.join()
        child.pipe.close()


def with_own_messages(config: Config, events: list[Prepared], shard: Shard) -> list[Prepared]:
    own = set(shard.publishers(config))
    return [
        event if number % config.publishers in own else replace(event, message="")
        for number, event in enumerate(events)
    ]


async def _start_together(children: list[_Child]) -> None:
    await _collect(children, "ready")
    start = time.perf_counter() + START_LEAD_SECONDS
    for child in children:
        child.send("start", start)


async def measure_in_processes(
    config: Config,
    spec: Spec | None,
    events: list[Prepared],
    shards: list[Shard],
    factory: QueryFactory | None = None,
) -> list[Measurement]:
    context = multiprocessing.get_context("spawn")
    children: list[_Child] = []
    succeeded = False
    try:
        for shard in shards:
            plan = Plan(config, spec, with_own_messages(config, events, shard), shard, factory)
            children.append(_Child(context, child_main, plan))
        await _start_together(children)
        accepted = [n for part in await _collect(children, "published") for n in part]
        for child in children:
            child.send("accepted", accepted)
        measurements = await _collect(children, "done")
        succeeded = True
    finally:
        _stop(children, succeeded)
    return measurements


async def fill_in_processes(
    config: Config, spec: Spec, count: int, shards: list[Shard]
) -> list[FillStats]:
    context = multiprocessing.get_context("spawn")
    children: list[_Child] = []
    succeeded = False
    try:
        for shard in shards:
            plan = FillPlan(config, spec, count, shard)
            children.append(_Child(context, fill_child_main, plan))
        await _start_together(children)
        parts = await _collect(children, "done")
        succeeded = True
    finally:
        _stop(children, succeeded)
    return parts
