import asyncio
import contextlib
import json
import multiprocessing
import os
import socket
import subprocess
import sys
import tempfile
from pathlib import Path

import pytest

from ..loadgen import __main__ as command_line
from ..loadgen import run as run_module
from ..loadgen.events import Prepared, Spec, prepare
from ..loadgen.processes import with_own_messages
from ..loadgen.queries import DEFAULT_WEIGHTS
from ..loadgen.run import build_report, run
from ..loadgen.stats import percentile, summarize_ms
from ..loadgen.worker import (
    FILTER_TYPES,
    Config,
    Measurement,
    SetupError,
    merge,
    numbers_of_publisher,
    split,
)
from ..nostr.client import RelayClient, open_websocket
from ..nostr.net import unix_sockets_supported
from ..refrelay.spawn import ROOT, spawn_refrelay

NEEDS_UNIX_SOCKETS = pytest.mark.skipif(
    not unix_sockets_supported(), reason="Unix ドメインソケットを利用できない"
)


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


@pytest.mark.parametrize(
    ("connections", "publishers", "processes", "total"),
    [(10, 2, 1, 1000), (500, 2, 4, 401), (10, 8, 3, 20_000), (7, 5, 16, 3), (0, 3, 2, 10)],
)
def test_shards_add_up_to_the_requested_load(connections, publishers, processes, total):
    config = Config(url="", connections=connections, publishers=publishers, processes=processes)
    shards = split(config)
    assert len(shards) == min(processes, max(connections, publishers))
    for part in (lambda s: s.subscribers(config), lambda s: s.publishers(config)):
        sizes = [len(part(shard)) for shard in shards]
        assert max(sizes) - min(sizes) <= 1
    assert sorted(n for s in shards for n in s.subscribers(config)) == list(range(connections))
    assert sorted(n for s in shards for n in s.publishers(config)) == list(range(publishers))
    numbers = [
        number
        for shard in shards
        for publisher in shard.publishers(config)
        for number in numbers_of_publisher(config, publisher, total)
    ]
    assert sorted(numbers) == list(range(total))


def test_each_event_is_published_by_exactly_one_process():
    config = Config(url="", connections=4, publishers=5, processes=3)
    events = [Prepared(str(n), "pubkey", 1, "tag", f"message {n}") for n in range(23)]
    handed_out = [with_own_messages(config, events, shard) for shard in split(config)]
    for part in handed_out:
        assert [event.id for event in part] == [event.id for event in events]
    messages = [event.message for part in handed_out for event in part if event.message]
    assert sorted(messages) == sorted(event.message for event in events)


def test_percentiles_come_from_the_values_of_all_processes():
    fast = Measurement(ok_latency=[0.001] * 9)
    slow = Measurement(ok_latency=[0.101])
    summary = summarize_ms(merge([fast, slow]).ok_latency)
    assert summary["count"] == 10
    assert summary["mean"] == 11.0
    assert summary["p50"] == 1.0
    assert summary["p99"] == 101.0


def test_deliveries_are_matched_across_processes():
    events = [Prepared(str(n), "pubkey", 1, "tag", "") for n in range(2)]
    publisher = Measurement(
        sent_at={0: 1.0, 1: 1.5},
        accepted=[0, 1],
        ok_latency=[0.001, 0.001],
        started=1.0,
        finished=3.0,
        last_send=1.5,
    )
    subscriber = Measurement(
        deliveries=[(0, 1.002)], duplicates=1, started=1.0, finished=4.0, last_delivery=1.002
    )
    publisher.fanout.everything = 1
    subscriber.fanout.everything = 1
    report = build_report(Config(url=""), events, 2, 0.0, merge([publisher, subscriber]))
    assert report["processes"] == 2
    assert report["elapsed_s"] == 3.0
    assert report["events"]["sent"] == report["events"]["accepted"] == 2
    assert report["deliveries"] == {"expected": 4, "received": 1, "foreign": 0}
    assert report["errors"]["missing_deliveries"] == 3
    assert report["errors"]["duplicate_deliveries"] == 1
    assert report["latency_ms"]["delivery"]["p50"] == 2.0


@pytest.mark.parametrize("filter_type", FILTER_TYPES)
async def test_small_run_in_several_processes(relay, filter_type):
    report = await run(_small(relay, filter=filter_type, kinds=(1, 7), processes=3, duration=1))
    assert report["processes"] == 3
    assert report["errors"]["total"] == 0, report["errors"]
    assert report["events"]["sent"] == report["events"]["accepted"] == 60
    assert report["deliveries"]["received"] == report["deliveries"]["expected"] > 0
    assert report["deliveries"]["foreign"] == 0
    assert report["latency_ms"]["ok"]["count"] == 60
    assert report["latency_ms"]["delivery"]["count"] == report["deliveries"]["received"]
    assert 0 < report["latency_ms"]["delivery"]["max"] < 10_000
    assert report["elapsed_s"] >= 59 / 60


async def test_processes_count_the_same_deliveries_as_one(monkeypatch):
    monkeypatch.setattr(run_module.secrets, "token_hex", lambda _bytes: "same-run")
    reports = []
    for processes in (1, 3):
        with spawn_refrelay() as url:
            config = _small(url, filter="mix", connections=7, subscriptions=3, processes=processes)
            reports.append(await run(config))
    alone, split_up = reports
    assert alone["deliveries"] == split_up["deliveries"]
    assert alone["events"] == split_up["events"]
    assert alone["errors"] == split_up["errors"]


async def test_as_fast_as_possible_in_several_processes(relay):
    report = await run(_small(relay, rate=0, duration=10, events=41, publishers=3, processes=3))
    assert report["errors"]["total"] == 0, report["errors"]
    assert report["events"]["accepted"] == 41


def _closed_port_url():
    with socket.socket() as unused:
        unused.bind(("127.0.0.1", 0))
        return f"ws://127.0.0.1:{unused.getsockname()[1]}"


async def test_failure_to_connect_in_a_child_stops_every_child():
    with pytest.raises(SetupError, match="子プロセス .* の処理に失敗した: 接続に失敗した"):
        await run(_small(_closed_port_url(), processes=3))
    assert multiprocessing.active_children() == []


async def test_a_child_that_dies_stops_the_run(relay):
    running = asyncio.create_task(run(_small(relay, rate=20, duration=20, processes=3)))
    while len(multiprocessing.active_children()) < 3:
        assert not running.done()
        await asyncio.sleep(0.05)
    multiprocessing.active_children()[0].kill()
    with pytest.raises(SetupError, match="途中で終了した"):
        await running
    assert multiprocessing.active_children() == []


def _cli(*arguments):
    return subprocess.run(
        [sys.executable, "-m", "tools.loadgen", *arguments],
        cwd=ROOT,
        env={**os.environ, "PYTHONIOENCODING": "utf-8"},
        capture_output=True,
        encoding="utf-8",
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


def test_command_line_fails_when_a_child_fails():
    result = _cli("--url", _closed_port_url(), "--processes", "2", "--rate", "10")
    assert result.returncode == 1, result.stderr
    assert "子プロセス" in result.stderr


def test_unix_socket_does_not_need_a_loopback_url(monkeypatch, capsys):
    seen = []

    async def record(config):
        seen.append(config)
        return {}

    arguments = ["--url", "ws://relay.example.invalid/", "--unix-socket", "relay.sock"]
    monkeypatch.setattr(command_line, "run", record)
    monkeypatch.setattr(command_line, "unix_sockets_supported", lambda: True)
    monkeypatch.setattr(sys, "argv", ["loadgen", *arguments])
    assert command_line.main() == 0
    assert seen[0].unix_socket == "relay.sock"
    assert json.loads(capsys.readouterr().out) == {}


def test_unix_socket_is_refused_where_unsupported(monkeypatch):
    monkeypatch.delattr(asyncio, "open_unix_connection", raising=False)
    with pytest.raises(OSError, match="Unix ドメインソケットに接続できない"):
        open_websocket("ws://localhost/", "relay.sock")


@pytest.mark.skipif(unix_sockets_supported(), reason="Unix ドメインソケットを利用できる")
def test_command_line_explains_that_unix_sockets_are_unavailable():
    result = _cli("--url", "ws://localhost/", "--unix-socket", "relay.sock")
    assert result.returncode == 2
    assert "Unix ドメインソケットに接続できない" in result.stderr


async def test_unix_socket_path_reaches_the_event_loop(relay, monkeypatch):
    loop = asyncio.get_running_loop()
    port = int(relay.rsplit(":", 1)[1])
    paths = []

    async def connect_over_tcp(factory, path=None):
        paths.append(path)
        return await loop.create_connection(factory, "127.0.0.1", port)

    monkeypatch.setattr(asyncio, "open_unix_connection", connect_over_tcp, raising=False)
    monkeypatch.setattr(loop, "create_unix_connection", connect_over_tcp, raising=False)
    async with await RelayClient.open("ws://relay.invalid/", unix_socket="client.sock") as client:
        assert await client.req("s", {"ids": ["0" * 64]}) == []
    report = await run(_small("ws://relay.invalid/", unix_socket="load.sock"))
    assert report["errors"]["total"] == 0, report["errors"]
    assert paths == ["client.sock"] + ["load.sock"] * 5


async def _copy(reader, writer):
    with contextlib.suppress(ConnectionError):
        while data := await reader.read(65536):
            writer.write(data)
            await writer.drain()
    writer.close()


@contextlib.asynccontextmanager
async def _unix_socket_in_front_of(url):
    port = int(url.rsplit(":", 1)[1])

    async def forward(reader, writer):
        relay_reader, relay_writer = await asyncio.open_connection("127.0.0.1", port)
        await asyncio.gather(_copy(reader, relay_writer), _copy(relay_reader, writer))

    with tempfile.TemporaryDirectory() as directory:
        path = str(Path(directory) / "relay.sock")
        async with await asyncio.start_unix_server(forward, path):
            yield path


def _fill_config(url, dataset, **overrides):
    values = {"fill": True, "events": 200, "authors": 4, "tags": 4, "sign_processes": 1}
    return Config(url=url, dataset=str(dataset), **{**values, **overrides})


def _query_config(url, dataset, **overrides):
    values = {
        "queries": DEFAULT_WEIGHTS,
        "query_connections": 3,
        "query_rate": 0,
        "query_count": 30,
    }
    return Config(url=url, dataset=str(dataset), **{**values, **overrides})


@NEEDS_UNIX_SOCKETS
@pytest.mark.parametrize("processes", [1, 3])
async def test_small_run_over_a_unix_socket(relay, processes):
    async with _unix_socket_in_front_of(relay) as path:
        config = _small("ws://localhost/", unix_socket=path, processes=processes)
        report = await run(config)
    assert report["errors"]["total"] == 0, report["errors"]
    assert report["deliveries"]["received"] == report["deliveries"]["expected"] > 0


@NEEDS_UNIX_SOCKETS
@pytest.mark.parametrize("processes", [1, 3])
async def test_fill_and_queries_over_a_unix_socket(relay, processes, tmp_path):
    dataset = tmp_path / "dataset.json"
    async with _unix_socket_in_front_of(relay) as path:
        options = {"unix_socket": path, "processes": processes}
        filled = await run(_fill_config("ws://localhost/", dataset, publishers=3, **options))
        report = await run(_query_config("ws://localhost/", dataset, **options))
    assert filled["errors"]["total"] == 0, filled["errors"]
    assert report["errors"]["total"] == 0, report["errors"]
    assert report["queries"]["eose"] == 30


async def test_fill_and_queries_use_the_unix_socket_path(relay, monkeypatch, tmp_path):
    loop = asyncio.get_running_loop()
    port = int(relay.rsplit(":", 1)[1])
    paths = []

    async def connect_over_tcp(factory, path=None):
        paths.append(path)
        return await loop.create_connection(factory, "127.0.0.1", port)

    monkeypatch.setattr(asyncio, "open_unix_connection", connect_over_tcp, raising=False)
    monkeypatch.setattr(loop, "create_unix_connection", connect_over_tcp, raising=False)
    dataset = tmp_path / "dataset.json"
    await run(_fill_config("ws://relay.invalid/", dataset, unix_socket="fill.sock"))
    report = await run(_query_config("ws://relay.invalid/", dataset, unix_socket="query.sock"))
    assert report["errors"]["total"] == 0, report["errors"]
    assert paths == ["fill.sock"] * 2 + ["query.sock"] * 3
