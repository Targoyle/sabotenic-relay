import os
import secrets
import time
from collections import Counter
from dataclasses import asdict
from typing import Any

from .events import Prepared, Spec, prepare
from .processes import measure_in_processes
from .stats import summarize_ms
from .worker import Config, Measurement, SetupError, Solo, measure, merge, split


def _per_second(count: int, start: float, end: float) -> float:
    return round(count / (end - start), 1) if end > start else 0.0


def build_report(
    config: Config,
    events: list[Prepared],
    processes: int,
    prepare_seconds: float,
    total: Measurement,
) -> dict[str, Any]:
    start = total.started
    deliveries = [(n, at) for n, at in total.deliveries if n in total.sent_at]
    delivered = Counter(n for n, _ in deliveries)
    delivery_latency = [at - total.sent_at[n] for n, at in deliveries]
    expected = sum(total.fanout.of(events[n]) for n in total.accepted)
    missing = sum(max(0, total.fanout.of(events[n]) - delivered[n]) for n in total.accepted)
    errors = {
        "rejected": sum(total.rejected.values()),
        "no_reply": len(total.waiting),
        "missing_deliveries": missing,
        "duplicate_deliveries": total.duplicates,
        "notice": total.errors["notice"],
        "closed": total.errors["closed"],
        "connection": total.errors["connection"],
    }
    return {
        "config": asdict(config),
        "processes": processes,
        "prepare_s": round(prepare_seconds, 3),
        "elapsed_s": round(total.finished - start, 3),
        "events": {
            "prepared": len(events),
            "sent": len(total.sent_at),
            "accepted": len(total.accepted),
            "rejected": dict(total.rejected),
        },
        "deliveries": {
            "expected": expected,
            "received": len(deliveries),
            "foreign": total.foreign + len(total.deliveries) - len(deliveries),
        },
        "per_second": {
            "sent": _per_second(len(total.sent_at), start, total.last_send),
            "ok": _per_second(len(total.ok_latency), start, total.last_ok),
            "deliveries": _per_second(len(deliveries), start, total.last_delivery),
        },
        "latency_ms": {
            "ok": summarize_ms(total.ok_latency),
            "delivery": summarize_ms(delivery_latency),
        },
        "send_lag_ms": summarize_ms(total.send_lag),
        "errors": {"total": sum(errors.values()), **errors},
    }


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
    events = prepare(spec, count, config.sign_processes or os.cpu_count() or 1)
    prepare_seconds = time.perf_counter() - prepare_started

    shards = split(config)
    if len(shards) == 1:
        parts = [await measure(config, spec, events, shards[0], Solo())]
    else:
        parts = await measure_in_processes(config, spec, events, shards)
    return build_report(config, events, len(shards), prepare_seconds, merge(parts))
