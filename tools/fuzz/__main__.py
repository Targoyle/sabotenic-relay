import argparse
import asyncio
import logging
import os
import shutil
import sys
import time
from collections import Counter
from collections.abc import Awaitable, Callable
from dataclasses import dataclass, field
from pathlib import Path
from random import Random
from typing import Any

from ..nostr.event import Key, make_event
from .corpus import Corpus, dump, make_crowd
from .frames import fuzz_frames
from .messages import fuzz_messages
from .relay import PROFILES, RelayFailed, RelayProcess, dump_summary, read_gauges
from .requests import check_pages, fuzz_http
from .sequences import fuzz_sequence
from .wire import TEXT, Finding, Peer, PeerClosed, Target

PROBER = "127.0.0.2"
SCRAPER = "127.0.0.3"
PROBE_INTERVAL = 0.25
SLOWEST_PROBE = 5.0
SETTLE_PATIENCE = 40.0
CROWD_SIZE = 1200
MOST_FINDINGS = 40
MUST_RETURN_TO_ZERO = (
    "connections_open",
    "subscriptions_open",
    "subscriptions_registering",
    "syncs_open",
    "write_queue_events",
    "query_queue_jobs",
    'memory_bytes{use="send"}',
    'memory_bytes{use="write_queue"}',
    'memory_bytes{use="syncs"}',
    "memory_of_queries",
)
INDEX_BYTES = "subscription_index_bytes"
EMPTY_INDEX_BYTES = 2048

Case = Callable[[Target, Random, str, Corpus], Awaitable[int]]


async def _http(target: Target, random: Random, source: str, corpus: Corpus) -> int:
    return await fuzz_http(target, random, source)


LAYERS: dict[str, Case] = {
    "http": _http,
    "frames": fuzz_frames,
    "messages": fuzz_messages,
    "sequences": fuzz_sequence,
}


@dataclass
class Report:
    cases: Counter[str] = field(default_factory=Counter)
    messages: Counter[str] = field(default_factory=Counter)
    closed_early: Counter[str] = field(default_factory=Counter)
    findings: list[str] = field(default_factory=list)
    slowest_probe: float = 0.0
    slowest_sync: float = 0.0
    probes: int = 0
    anonymous_kib: list[int | None] = field(default_factory=list)

    def add(self, finding: str) -> None:
        if len(self.findings) < MOST_FINDINGS:
            self.findings.append(finding)
            print(f"[欠陥の候補] {finding}", flush=True)


async def run_case(
    target: Target, layer: str, seed: int, number: int, crowd: list[Any], report: Report
) -> None:
    random = Random(f"{seed}:{layer}:{number}")
    corpus = Corpus(random, crowd)
    name = f"{layer}:{number}（シード {seed}）"
    try:
        sent = await LAYERS[layer](target, random, source_of_case(layer, number), corpus)
        report.messages[layer] += sent
    except Finding as finding:
        report.add(f"{name}: {finding}")
    except PeerClosed as closed:
        report.closed_early[f"{layer}: {closed}"] += 1
    except (ConnectionError, OSError) as error:
        report.closed_early[f"{layer}: {type(error).__name__} {error.errno}"] += 1
    except (ArithmeticError, LookupError, TypeError, ValueError) as error:
        report.add(f"{name}: 試験側の例外 {type(error).__name__}: {error}")
    report.cases[layer] += 1


def source_of_case(layer: str, number: int) -> str:
    group = 10 + list(LAYERS).index(layer) * 10 + number // 62_500 % 10
    return f"127.{group}.{number // 250 % 250}.{number % 250 + 1}"


def _sync_once(path: Path) -> float:
    started = time.monotonic()
    with path.open("wb") as file:
        file.write(b"x" * 4096)
        file.flush()
        os.fsync(file.fileno())
    return time.monotonic() - started


async def watch_disk(folder: Path, report: Report, stopped: asyncio.Event) -> None:
    while not stopped.is_set():
        took = await asyncio.to_thread(_sync_once, folder / "sync-check")
        report.slowest_sync = max(report.slowest_sync, took)
        await asyncio.sleep(PROBE_INTERVAL)


async def probe(target: Target, report: Report, stopped: asyncio.Event) -> None:
    key = Key.from_label("sabotenic fuzz prober")
    number = 0
    while not stopped.is_set():
        try:
            peer = await Peer.open(target, PROBER)
            peer.send_text(dump(["REQ", "live", {"authors": [key.pubkey], "limit": 0}]))
            await peer.settle(1)
            while not stopped.is_set():
                number += 1
                await _probe_once(peer, key, number, report)
                await asyncio.sleep(PROBE_INTERVAL)
            await peer.finish()
        except (Finding, PeerClosed, OSError, TimeoutError) as error:
            report.add(f"正常な接続の確認（{number} 回目）: {type(error).__name__}: {error}")
            await asyncio.sleep(1)


async def _probe_once(peer: Peer, key: Key, number: int, report: Report) -> None:
    event = make_event(key, content=f"probe {number}")
    started = time.monotonic()
    peer.send_text(dump(["EVENT", event]))
    peer.send_text(dump(["REQ", "own", {"ids": [event["id"]]}]))
    ok = eose = None
    is_delivered = False
    while ok is None or eose is None or (ok[2] and not is_delivered):
        opcode, message = await peer.receive(SLOWEST_PROBE)
        if opcode != TEXT:
            continue
        if message[0] == "OK" and message[1] == event["id"]:
            ok = message
        elif message[0] in ("EOSE", "CLOSED") and message[1] == "own":
            eose = message
        elif message[0] == "EVENT" and message[1] == "live":
            is_delivered = is_delivered or message[2] == event
        elif message[0] == "CLOSED":
            raise Finding(f"正常な購読が閉じられた: {message}")
    report.probes += 1
    report.slowest_probe = max(report.slowest_probe, time.monotonic() - started)
    if not ok[2] and "storage" not in ok[3] and "rate-limited" not in ok[3]:
        raise Finding(f"正常な投稿が拒否された: {ok}")


async def run_layer(
    target: Target, layer: str, options: argparse.Namespace, crowd: list[Any], report: Report
) -> None:
    numbers = iter(range(options.first, options.first + options.cases))
    deadline = time.monotonic() + options.seconds

    async def work() -> None:
        for number in numbers:
            if time.monotonic() > deadline:
                return
            await run_case(target, layer, options.seed, number, crowd, report)

    await asyncio.gather(*(work() for _ in range(options.parallel)))


def left_over(gauges: dict[str, float], workers: int) -> dict[str, float]:
    of_queries = gauges['memory_bytes{use="subscriptions_and_queries"}'] - gauges[INDEX_BYTES]
    checked = {**gauges, "memory_of_queries": of_queries}
    left = {name: checked[name] for name in MUST_RETURN_TO_ZERO if checked[name]}
    if gauges[INDEX_BYTES] > workers * EMPTY_INDEX_BYTES:
        left[INDEX_BYTES] = gauges[INDEX_BYTES]
    return left


async def wait_until_idle(target: Target) -> dict[str, float]:
    deadline = time.monotonic() + SETTLE_PATIENCE
    left: dict[str, float] = {"unread": 1}
    while left and time.monotonic() < deadline:
        try:
            left = left_over(await read_gauges(target, SCRAPER), os.cpu_count() or 1)
        except (OSError, TimeoutError, ValueError) as error:
            left = {f"unread ({type(error).__name__})": 1}
        await asyncio.sleep(0.2)
    return left


async def run(options: argparse.Namespace) -> bool:
    folder = Path(options.folder) / options.profile
    relay = RelayProcess(Path(options.relay), folder, options.profile)
    if folder.exists():
        if not relay.crowd.is_file():
            sys.exit(f"前回の試験が作ったディレクトリではないため、削除しない: {folder}")
        shutil.rmtree(folder)
    crowd = make_crowd(CROWD_SIZE)
    await relay.prepare(crowd)
    target = await relay.start()
    report = Report()
    report.anonymous_kib.append(relay.anonymous_kib())
    for _ in range(options.passes):
        stopped = asyncio.Event()
        prober = asyncio.create_task(probe(target, report, stopped))
        disk = asyncio.create_task(watch_disk(folder, report, stopped))
        layers = [name for name in options.layers.split(",") if name in LAYERS]
        await asyncio.gather(
            *(run_layer(target, layer, options, crowd, report) for layer in layers)
        )
        stopped.set()
        await asyncio.gather(prober, disk)
        if not relay.is_running:
            report.add("リレーのプロセスが終了した")
            break
        if left := await wait_until_idle(target):
            report.add(f"接続をすべて閉じても計測値が 0 に戻らない: {left}")
        report.anonymous_kib.append(relay.anonymous_kib())
        try:
            await check_pages(target, SCRAPER)
        except (Finding, OSError) as error:
            report.add(f"試験後のページの確認: {error}")
        options.first += options.cases
    await _stop_and_check(relay, target, options, crowd, report)
    summary = {
        "profile": options.profile,
        "seed": options.seed,
        "cases": report.cases,
        "messages": report.messages,
        "closed_early": dict(report.closed_early.most_common(12)),
        "probes": report.probes,
        "slowest_probe_ms": round(report.slowest_probe * 1000),
        "slowest_sync_ms": round(report.slowest_sync * 1000),
        "anonymous_kib": report.anonymous_kib,
        "complaints": relay.complaints()[:20],
        "findings": len(report.findings),
    }
    print(dump_summary(summary))
    return not report.findings


async def _stop_and_check(
    relay: RelayProcess,
    target: Target,
    options: argparse.Namespace,
    crowd: list[Any],
    report: Report,
) -> None:
    unfinished = [
        asyncio.create_task(
            run_case(target, "sequences", options.seed, 10**6 + number, crowd, Report())
        )
        for number in range(8 if options.stop_while_busy and relay.is_running else 0)
    ]
    await asyncio.sleep(0.05)
    try:
        status = await relay.stop()
        if status != 0:
            report.add(f"リレーの終了コードが {status}")
    except RelayFailed as error:
        report.add(str(error))
    for task in unfinished:
        task.cancel()
    await asyncio.gather(*unfinished, return_exceptions=True)
    try:
        await relay.command("check-database", "--config", str(relay.config))
    except RelayFailed as error:
        report.add(str(error))


def parse_arguments(arguments: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        prog="python -m tools.fuzz",
        description="手元で起動したリレーに不正な入力を送り、応答と後始末を確認する",
    )
    parser.add_argument("--relay", default=".build/cargo/debug/sabotenic-relay")
    parser.add_argument("--folder", default=".build/fuzz")
    parser.add_argument("--profile", choices=PROFILES, default="everything")
    parser.add_argument("--layers", default=",".join(LAYERS))
    parser.add_argument("--seed", type=int, default=1)
    parser.add_argument("--first", type=int, default=0)
    parser.add_argument("--cases", type=int, default=1_000_000)
    parser.add_argument("--seconds", type=float, default=20.0)
    parser.add_argument("--passes", type=int, default=1)
    parser.add_argument("--parallel", type=int, default=6)
    parser.add_argument("--stop-while-busy", action="store_true")
    return parser.parse_args(arguments)


def main() -> int:
    logging.getLogger("asyncio").setLevel(logging.CRITICAL)
    return 0 if asyncio.run(run(parse_arguments(sys.argv[1:]))) else 1


if __name__ == "__main__":
    sys.exit(main())
