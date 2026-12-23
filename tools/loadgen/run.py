import os
import secrets
import time
from collections import Counter
from dataclasses import asdict, replace
from pathlib import Path
from typing import Any

from .dataset import Dataset
from .events import Prepared, Spec, prepare
from .fill import build_fill_report, fill_shard, merge_fill
from .processes import fill_in_processes, measure_in_processes
from .queries import QueryFactory, build_query_report, total_queries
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
    if config.queries is not None:
        errors["query_unanswered"] = total.queries.unanswered
        errors["query_mismatched"] = total.queries.mismatched
        errors["query_over_limit"] = total.queries.over_limit
    report = {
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
    if config.queries is not None:
        report["queries"] = build_query_report(total.queries, start)
    return report


def _new_spec(config: Config) -> Spec:
    return Spec(
        run_id=secrets.token_hex(6),
        authors=config.authors,
        tags=config.tags,
        kinds=config.kinds,
        content_bytes=config.content_bytes,
        created_at=int(time.time()),
        created_at_spread=config.created_at_spread,
    )


def _spec_of_new_events(config: Config, dataset: Dataset | None) -> Spec:
    if dataset is None:
        return _new_spec(config)
    return Spec(
        run_id=dataset.run_id,
        authors=dataset.authors,
        tags=dataset.tags,
        kinds=config.kinds,
        content_bytes=config.content_bytes,
        created_at=int(time.time()),
        created_at_spread=config.created_at_spread,
        batch=secrets.token_hex(6),
    )


def _sign_processes(config: Config) -> int:
    return config.sign_processes or os.cpu_count() or 1


async def fill(config: Config) -> dict[str, Any]:
    count = config.events
    spec = replace(_new_spec(config), created_at_order=config.created_at_order, events=count)
    shards = split(config)
    if len(shards) == 1:
        parts = [await fill_shard(config, spec, count, shards[0], Solo(), _sign_processes(config))]
    else:
        parts = await fill_in_processes(config, spec, count, shards)
    total = merge_fill(parts)
    if not total.accepted:
        raise SetupError(f"イベントが 1 件も受理されなかった: {dict(total.rejected)}")
    Dataset(
        run_id=spec.run_id,
        authors=spec.authors,
        tags=spec.tags,
        kinds=spec.kinds,
        content_bytes=spec.content_bytes,
        created_at=spec.created_at,
        created_at_spread=spec.created_at_spread,
        events=count,
        created_at_order=spec.created_at_order,
    ).save(Path(config.dataset))
    return build_fill_report(config, count, len(shards), total)


async def run(config: Config) -> dict[str, Any]:
    if config.fill:
        return await fill(config)
    dataset = None if config.queries is None else Dataset.load(Path(config.dataset))
    total_of_queries = total_queries(config.query_rate, config.duration, config.query_count)
    no_queries = total_of_queries == 0 or (total_of_queries is None and not config.duration)
    if dataset is not None and no_queries:
        raise SetupError("クエリ件数が 0 です。--query-rate と --duration を確認してください")
    spec = _spec_of_new_events(config, dataset) if config.publishing else None
    count = int(config.rate * config.duration) if config.rate else config.events
    if spec is not None and count < 1:
        raise SetupError("送信件数が 0 です。--rate と --duration を確認してください")
    prepare_started = time.perf_counter()
    events = [] if spec is None else prepare(spec, count, _sign_processes(config))
    factory = (
        None
        if dataset is None
        else QueryFactory.from_dataset(
            dataset, config.queries, config.query_seed, config.home_window
        )
    )
    prepare_seconds = time.perf_counter() - prepare_started

    shards = split(config)
    if len(shards) == 1:
        parts = [await measure(config, spec, events, shards[0], Solo(), factory)]
    else:
        parts = await measure_in_processes(config, spec, events, shards, factory)
    report = build_report(config, events, len(shards), prepare_seconds, merge(parts))
    if dataset is not None:
        report["queries"]["dataset_events"] = dataset.events
    return report
