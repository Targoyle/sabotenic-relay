import asyncio
import contextlib
import itertools
import json
import time
from collections.abc import Collection
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

from ..loadgen.stats import summarize_ms
from ..nostr.client import Closed, ProtocolError
from ..nostr.event import Key
from .authors import mined_event
from .clients import open_client, publish_plans
from .ledger import Ledger, Plan
from .load import INTERRUPTIONS, KIND_NOTE, PATIENCE_SECONDS, Load, run_load
from .relay_process import RelayFailed, RelayProcess, count_warnings, problem_lines
from .settings import (
    MIB,
    Tables,
    example_tables,
    memory_left_when_idle,
    memory_limit,
    mixed_load_tables,
    to_toml,
    with_changes,
)

SAMPLE_SECONDS = 0.5
SAMPLES_PER_REPORTED_POINT = 10
MAPPINGS = "smaps.txt"
SEGMENTS = "search/*.segment"
SETTLE_SECONDS = 20.0
STOP_SECONDS = 20.0
GRACE_SECONDS = 25.0
SLOWEST_PROBE_SECONDS = 15.0
OPEN_COUNTS = (
    "connections_open",
    "subscriptions_open",
    "subscriptions_registering",
    "syncs_open",
    "write_queue_events",
    "query_queue_jobs",
)
MEMORY_IN_USE = 'memory_bytes{use="'
SUBSCRIPTION_MEMORY = 'memory_bytes{use="subscriptions_and_queries"}'


@dataclass
class Peaks:
    memory: dict[str, int] = field(default_factory=dict)
    metrics: dict[str, float] = field(default_factory=dict)
    anonymous: list[int] = field(default_factory=list)
    segments: list[int] = field(default_factory=list)

    def add(self, memory: dict[str, int], metrics: dict[str, float]) -> None:
        for name, value in memory.items():
            self.memory[name] = max(value, self.memory.get(name, 0))
        self.anonymous.append(memory["RssAnon"])
        for name, value in metrics.items():
            if name.startswith(MEMORY_IN_USE) or name in OPEN_COUNTS:
                self.metrics[name] = max(value, self.metrics.get(name, 0))


def left_over(metrics: dict[str, float], allowed_subscription_bytes: int) -> dict[str, float]:
    missing = {*OPEN_COUNTS, SUBSCRIPTION_MEMORY} - metrics.keys()
    if missing:
        raise RelayFailed(f"the metrics do not include {', '.join(sorted(missing))}")
    left = {
        name: value
        for name, value in metrics.items()
        if value and (name in OPEN_COUNTS or name.startswith(MEMORY_IN_USE))
    }
    if left.get(SUBSCRIPTION_MEMORY, 0) <= allowed_subscription_bytes:
        left.pop(SUBSCRIPTION_MEMORY, None)
    return left


def file_bytes(folder: Path) -> int:
    return sum(path.stat().st_size for path in folder.rglob("*") if path.is_file())


async def watch(relay: RelayProcess, database: Path, peaks: Peaks) -> None:
    started_at = time.monotonic()
    for samples_taken in itertools.count(1):
        metrics = await asyncio.to_thread(relay.metrics)
        peaks.add(relay.memory(), metrics)
        peaks.segments.append(len(list(database.glob(SEGMENTS))))
        next_at = started_at + samples_taken * SAMPLE_SECONDS
        await asyncio.sleep(max(0.0, next_at - time.monotonic()))


async def wait_until_released(relay: RelayProcess, allowed: int) -> dict[str, float]:
    deadline = time.monotonic() + SETTLE_SECONDS
    while True:
        left = left_over(await asyncio.to_thread(relay.metrics), allowed)
        if not left or time.monotonic() > deadline:
            return left
        await asyncio.sleep(0.1)


async def trouble_with_one_more_event(relay: RelayProcess, ledger: Ledger) -> str | None:
    plan = Plan(mined_event(Key.from_label("soak last"), KIND_NOTE, "after the load"))
    try:
        async with await open_client(relay.url, "192.0.2.250", PATIENCE_SECONDS) as client:
            ((_, ok),) = await publish_plans(client, [plan], ledger)
            events = await client.req("last", {"ids": [plan.id]})
    except (Closed, ProtocolError, TimeoutError, *INTERRUPTIONS) as error:
        return f"{type(error).__name__}: {error}"
    if not ok.accepted:
        return ok.message
    return None if [event["id"] for event in events] == [plan.id] else "it was not returned"


def exported_ids(relay: RelayProcess) -> set[str]:
    result = relay.command("export")
    if result.returncode != 0:
        raise RelayFailed(f"export exited with {result.returncode}: {result.stderr}")
    return {json.loads(line)["id"] for line in result.stdout.splitlines()}


def ledger_problems(relay: RelayProcess, ledger: Ledger) -> list[str]:
    now = int(time.time())
    mismatch = ledger.compare(exported_ids(relay), now)
    problems = []
    if mismatch.lost:
        problems.append(f"{len(mismatch.lost)} accepted events were lost: {mismatch.lost[:3]}")
    if mismatch.revived:
        problems.append(
            f"{len(mismatch.revived)} removed events are stored: {mismatch.revived[:3]}"
        )
    return problems


def in_mib(memory: dict[str, float]) -> dict[str, float]:
    return {name: round(value / MIB, 2) for name, value in memory.items()}


async def put_under_load(
    relay: RelayProcess,
    tables: Tables,
    load: Load,
    seconds: float,
    only: Collection[str],
) -> tuple[dict[str, Any], Ledger, list[str]]:
    idle = relay.memory()
    allowed = memory_left_when_idle(tables)
    peaks = Peaks()
    database = Path(tables["storage"]["path"])
    watching = asyncio.create_task(watch(relay, database, peaks))
    try:
        await run_load(load, GRACE_SECONDS, only)
    finally:
        watching.cancel()
        with contextlib.suppress(asyncio.CancelledError):
            await watching
    failures = load.faults
    left = await wait_until_released(relay, allowed)
    if left:
        failures.append(f"still counted {SETTLE_SECONDS} seconds after the load: {left}")
    trouble = await trouble_with_one_more_event(relay, load.ledger)
    if trouble is not None:
        failures.append(f"an event could not be stored and read after the load: {trouble}")
    peaks.add(relay.memory(), {})

    counted = memory_limit(tables)
    files = file_bytes(database)
    anonymous_limit = idle["RssAnon"] + counted
    resident_limit = idle["VmRSS"] + counted + files
    if peaks.memory["RssAnon"] > anonymous_limit:
        failures.append("RssAnon exceeded the limit computed from the configuration")
    if peaks.memory["VmHWM"] > resident_limit:
        failures.append("VmHWM exceeded the limit computed from the configuration")
    slowest = max(load.probe_seconds, default=0.0)
    if slowest > SLOWEST_PROBE_SECONDS:
        failures.append(f"the slowest round trip of the probe took {slowest:.1f} seconds")
    report = {
        "seconds": seconds,
        "memory_mib": {
            "idle": in_mib(idle),
            "peak": in_mib(peaks.memory),
            "after_the_load": in_mib(relay.memory()),
            "limit_of_rss_anon": round(anonymous_limit / MIB, 2),
            "limit_of_vm_hwm": round(resident_limit / MIB, 2),
            "database_and_search_files": round(files / MIB, 2),
            "rss_anon_every_5_seconds": [
                round(value / MIB, 1) for value in peaks.anonymous[::SAMPLES_PER_REPORTED_POINT]
            ],
        },
        "peak_metrics": peaks.metrics,
        "search_segments_every_5_seconds": peaks.segments[::SAMPLES_PER_REPORTED_POINT],
        "search_segments_after_the_load": len(list(database.glob(SEGMENTS))),
        "search_ms": summarize_ms(load.search_seconds),
        "probe_ms": summarize_ms(load.probe_seconds),
        "events_that_must_be_stored": len(load.ledger.kept),
        "events_that_must_be_gone": len(load.ledger.gone),
        "counts": dict(sorted(load.counts.items())),
    }
    return report, load.ledger, failures


def run_mixed(
    binary: Path,
    folder: Path,
    seconds: float,
    seed: int,
    *,
    only: Collection[str] = (),
    changes: Tables | None = None,
) -> dict[str, Any]:
    admin_key = Key.from_label("soak administrator")
    tables = with_changes(
        mixed_load_tables(example_tables(), folder, admin_key.pubkey), changes or {}
    )
    config = folder / "relay.toml"
    config.write_text(to_toml(tables), encoding="utf-8")
    relay = RelayProcess(binary, config, folder / "relay.log")
    try:
        relay.generate_key(Path(tables["server"]["secret_key_file"]))
        relay.start()
        load = Load(relay.address, admin_key, seconds, seed)
        report, ledger, failures = asyncio.run(put_under_load(relay, tables, load, seconds, only))
        (folder / MAPPINGS).write_text(relay.memory_mappings(), encoding="utf-8")
        stopping_since = time.monotonic()
        exit_code = relay.terminate(STOP_SECONDS)
        report["stopped_in_seconds"] = round(time.monotonic() - stopping_since, 2)
    except (RelayFailed, OSError) as error:
        failure = f"the relay stopped working: {type(error).__name__}: {error}"
        return {"failures": [failure, *problem_lines(relay.log())]}
    finally:
        relay.kill()
    if exit_code != 0:
        failures.append(f"exit status after SIGTERM: {exit_code}")
    log = relay.log()
    failures += [f"log: {line}" for line in problem_lines(log)]
    problem = relay.database_problem()
    if problem is not None:
        failures.append(problem)
    failures += ledger_problems(relay, ledger)
    return {"failures": failures, "seed": seed, **report, "warnings": count_warnings(log)}
