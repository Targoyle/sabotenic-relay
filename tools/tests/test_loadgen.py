import json
import subprocess
import sys

import pytest

from ..loadgen.events import Spec, prepare
from ..loadgen.run import FILTER_TYPES, Config, run
from ..loadgen.stats import percentile, summarize_ms
from ..refrelay.spawn import ROOT, spawn_refrelay


@pytest.fixture(scope="module")
def relay():
    with spawn_refrelay() as url:
        yield url


def _small(url, **overrides):
    values = {
        "connections": 3,
        "subscriptions": 2,
        "publishers": 2,
        "rate": 60,
        "duration": 0.5,
        "authors": 4,
        "tags": 4,
        "content_bytes": 50,
        "drain_timeout": 5,
        "sign_processes": 1,
    }
    return Config(url=url, **{**values, **overrides})


def test_percentile_nearest_rank():
    values = [float(n) for n in range(1, 101)]
    assert percentile(values, 50) == 50
    assert percentile(values, 99) == 99
    assert percentile(values, 99.9) == 100
    assert percentile([7.0], 0) == 7.0
    with pytest.raises(ValueError):
        percentile([], 50)


def test_summary_is_in_milliseconds():
    assert summarize_ms([]) == {"count": 0}
    summary = summarize_ms([0.003, 0.001, 0.002])
    assert summary == {
        "count": 3,
        "mean": 2.0,
        "p50": 2.0,
        "p90": 3.0,
        "p99": 3.0,
        "p999": 3.0,
        "max": 3.0,
    }


def test_prepare_in_processes_gives_the_same_events():
    spec = Spec("run", authors=3, tags=3, kinds=(1, 7), content_bytes=40, created_at=1700000000)
    serial = prepare(spec, 5100, processes=1)
    parallel = prepare(spec, 5100, processes=2)
    assert [e.id for e in serial] == [e.id for e in parallel]
    assert len({e.id for e in serial}) == 5100


@pytest.mark.parametrize("filter_type", FILTER_TYPES)
async def test_small_run(relay, filter_type):
    report = await run(_small(relay, filter=filter_type, kinds=(1, 7)))
    assert report["errors"]["total"] == 0, report["errors"]
    assert report["events"]["sent"] == report["events"]["accepted"] == 30
    assert report["deliveries"]["received"] == report["deliveries"]["expected"] > 0
    assert report["latency_ms"]["ok"]["count"] == 30
    assert report["latency_ms"]["delivery"]["count"] == report["deliveries"]["received"]
    assert report["per_second"]["ok"] > 0


async def test_as_fast_as_possible(relay):
    report = await run(_small(relay, rate=0, duration=10, events=40))
    assert report["errors"]["total"] == 0, report["errors"]
    assert report["events"]["accepted"] == 40


async def test_rejections_are_counted(relay):
    report = await run(
        _small(relay, content_bytes=2_000_000, rate=2, duration=0.5, drain_timeout=1)
    )
    assert report["errors"]["total"] > 0


def _cli(*arguments):
    return subprocess.run(
        [sys.executable, "-m", "tools.loadgen", *arguments],
        cwd=ROOT,
        capture_output=True,
        text=True,
        timeout=60,
        check=False,
    )


def test_command_line_writes_json(relay, tmp_path):
    output = tmp_path / "report.json"
    result = _cli(
        "--url",
        relay,
        "--rate",
        "20",
        "--duration",
        "0.5",
        "--connections",
        "2",
        "--output",
        str(output),
    )
    assert result.returncode == 0, result.stderr
    assert json.loads(output.read_text(encoding="utf-8"))["events"]["accepted"] == 10


def test_command_line_refuses_remote_relay():
    result = _cli("--url", "wss://relay.example.invalid")
    assert result.returncode == 2
    assert "--allow-remote" in result.stderr
