import contextlib
import hashlib
import json
import os
import subprocess
import sys
from collections import Counter

import pytest
from websockets.asyncio.server import serve

from ..loadgen import fill as fill_module
from ..loadgen.__main__ import build_parser
from ..loadgen.dataset import Dataset
from ..loadgen.events import CREATED_AT_ORDERS, Spec, build_events, event_id
from ..loadgen.fill import numbers_of_shard
from ..loadgen.queries import (
    DEFAULT_WEIGHTS,
    QUERY_TYPES,
    QueryFactory,
    QueryStats,
    Sampler,
    build_query_report,
    parse_weights,
)
from ..loadgen.run import run
from ..loadgen.worker import Config, SetupError, split
from ..nostr.event import Key, make_event, to_json
from ..refrelay.filters import matches, parse_filter
from ..refrelay.spawn import ROOT, spawn_refrelay

CREATED_AT = 1_700_000_000
SPREAD = 86_400
HOME_ONLY = (("home", 1.0),)

MIX_QUERIES_OF_SEED_7 = (
    (0, "range", 100, "d990192805424a87ee0258fbe766f903238ff6177daa15a436e8d11b24f20765"),
    (1, "author", 20, "790bb63447830f1cd40dd69e67583cd2bd8eb458cd8deaac41b5ce55ab0bde68"),
    (2, "miss", 20, "ca351614ff01694aa3baa14d69907262598f0520c5fe752c9a2a6b21d2da7b3b"),
    (3, "author", 20, "37ed63cc6cf1435bff1d703d82e8718009a2e16c59450ac57f7b947dd6afd041"),
    (5, "timeline", 100, "58c6d1a53e60e892016da83156a6791dab407b82ad3f6e9d94e02a56e69cb695"),
    (6, "tag", 100, "395ce06d277a7d284482a751decd31b4a7f31d7242a00dd0d62880c29bef58d8"),
    (7, "timeline", 100, "964c4be834fb2b3a3cfbc01f093628d7466019b5c842451ed3c3729569ed81bd"),
    (9, "ids", 70, "133ef16d3b71e117587911d422123d81d9bc1040964043707d2d2d5db0caa6da"),
    (10, "range", 100, "d7441573178700dd5b77e54974097f97d5726e4285664377a181568bcc875c89"),
    (11, "ids", 56, "7ea1827f367c17ee37bd936f19871baa346c9085e92370b6e75a6875863aa482"),
    (22, "tag", 100, "133c5f973cec85697780c90037bfe309b6666f4b3e7b3a030fa3d50304071dec"),
    (27, "miss", 10, "36f724dc33e1762dd52c7b060bbd2ce92c383dc6d8e869be709c559d6c5fb5ea"),
    (1_000_000, "range", 100, "e7538e0076604086041f34bce6fe6cbc6356b02f3997caa71d2e8cb94704bd17"),
)

RANDOM_ORDER_NUMBERS = (0, 1, 2, 17, 299, 1_000_000)
RANDOM_ORDER_IDS = {
    0: [
        "8133a1286a95c70029dda3ae9e233cc900f22a6ccc6c476e5c9cafdf4f36f021",
        "ee7a5df343581810a679a5a8be230ad0e00ad68297155bb5b120ccac18e8160b",
        "0c3da447733d8820fed01112969cf66eea8e08bef397033ba54704b7757420d6",
        "fbded63cd4d4bbb14854559b040755ca5e57bd5327b0ab2c0739b97d1e989c0a",
        "45735b4f4a75d72b9d61e47fbcd605a945bf2cf55f4df52dbcf7cc839461b45e",
        "07498e1a75d055a235ae672bfefd5ce5692f3c2c41543f2eab73401c37b33293",
    ],
    SPREAD: [
        "e9398fd7e9078608d654987386ffe0a9d805a9fd5bb3998e5310c797872716dd",
        "93136fa0a5d8974afc8d133789a3ab058a08a96dbebee3970153adca980fb4d3",
        "1569f9099a5826b1c9f15f85363396bb0e522246e1a4a56250e2e9f0afebff4d",
        "d96da8de73c2c2ebb25245134883b7ee11ea3f9d59de9e224c36b9549256ff3e",
        "d3b33744e216cb8ca59e64068058fbe935febf3d5c6b886ecab98da2517efb40",
        "92e3b78ba3802c2b67cdc7800df26191b78e74dafc58c5d81a7fe685c582ceb0",
    ],
}


def _dataset(**overrides):
    values = {
        "run_id": "test",
        "authors": 700,
        "tags": 5,
        "kinds": (1, 6),
        "content_bytes": 40,
        "created_at": CREATED_AT,
        "created_at_spread": SPREAD,
        "events": 300,
    }
    return Dataset(**{**values, **overrides})


@pytest.fixture(scope="module")
def factory():
    return QueryFactory.from_dataset(_dataset(), DEFAULT_WEIGHTS, seed=7)


def _of_type(factory, name, count=2000):
    return [query for query in map(factory.build, range(count)) if query.type == name]


def test_weights_of_mix_and_of_chosen_types():
    assert parse_weights("mix") == DEFAULT_WEIGHTS
    assert parse_weights("tag") == (("tag", 1.0),)
    assert parse_weights("author=3,ids") == (("author", 3.0), ("ids", 1.0))
    only_when_chosen = {"home", "latest"}
    assert [name for name, _ in DEFAULT_WEIGHTS] == [
        name for name in QUERY_TYPES if name not in only_when_chosen
    ]


def test_home_と_latest_は_mix_に含まれず_種別を指定したときだけ使う(factory):
    assert not {"home", "latest"} & set(dict(parse_weights("mix")))
    assert all(factory.build(number).type not in ("home", "latest") for number in range(2000))
    assert parse_weights("home") == HOME_ONLY
    assert parse_weights("home=2,author=1") == (("home", 2.0), ("author", 1.0))


def test_mix_では固定した_seed_から固定したフィルターを生成する(factory):
    for number, name, limit, digest in MIX_QUERIES_OF_SEED_7:
        query = factory.build(number)
        text = json.dumps(query.filter, separators=(",", ":"))
        built = (query.type, query.limit, hashlib.sha256(text.encode()).hexdigest())
        assert built == (name, limit, digest), number


@pytest.mark.parametrize(
    "text", ["", "search", "tag,tag", "tag=0", "tag=-1", "tag=nan", "tag=inf", "tag=x", "mix,tag"]
)
def test_bad_weights_are_refused(text):
    with pytest.raises(ValueError):
        parse_weights(text)


def test_the_same_seed_builds_the_same_queries(factory):
    again = QueryFactory.from_dataset(_dataset(), DEFAULT_WEIGHTS, seed=7)
    other = QueryFactory.from_dataset(_dataset(), DEFAULT_WEIGHTS, seed=8)
    built = [factory.build(number) for number in range(200)]
    assert [again.build(number) for number in range(200)] == built
    assert [other.build(number) for number in range(200)] != built


def test_query_types_follow_the_weights(factory):
    counts = Counter(factory.build(number).type for number in range(20_000))
    for name, weight in DEFAULT_WEIGHTS:
        assert counts[name] / 20_000 == pytest.approx(weight / 100, abs=0.015)


def test_each_query_is_a_valid_filter_of_its_shape(factory):
    spec = _dataset().spec()
    pubkeys = {spec.key(index).pubkey for index in range(700)}
    for query in map(factory.build, range(500)):
        parse_filter(query.filter)
    for query in _of_type(factory, "author"):
        assert set(query.filter) == {"authors", "limit"}
        assert len(query.filter["authors"]) == 1 and query.filter["limit"] == query.limit == 20
    sizes = set()
    for query in _of_type(factory, "timeline"):
        authors = query.filter["authors"]
        assert 100 <= len(set(authors)) == len(authors) <= 500 and set(authors) <= pubkeys
        assert len(query.filter["kinds"]) == 1 and query.filter["kinds"][0] in (1, 6)
        assert query.limit == 100
        sizes.add(len(authors))
    assert len(sizes) > 50
    for query in _of_type(factory, "tag"):
        assert query.filter["#t"][0] in {spec.tag(index) for index in range(5)}
        assert query.limit == 100
    for query in _of_type(factory, "ids"):
        assert set(query.filter) == {"ids"}
        assert 10 <= len(set(query.filter["ids"])) == query.limit <= 100
    for query in _of_type(factory, "range"):
        since, until = query.filter["since"], query.filter["until"]
        assert CREATED_AT - SPREAD <= since < until <= CREATED_AT
        assert until - since == SPREAD // 100
    misses = _of_type(factory, "miss")
    assert {("authors" in query.filter) for query in misses} == {True, False}
    for query in misses:
        assert not set(query.filter.get("authors", ())) & pubkeys
        assert not set(query.filter.get("ids", ())) & set(factory.ids)


def test_a_small_dataset_limits_the_number_of_authors_and_ids():
    small = QueryFactory.from_dataset(_dataset(authors=3, events=4), DEFAULT_WEIGHTS, seed=0)
    assert all(len(q.filter["authors"]) == 3 for q in _of_type(small, "timeline", 200))
    assert all(len(q.filter["ids"]) == 4 for q in _of_type(small, "ids", 200))


def test_home_のフィルターはフォロー中タイムラインの形になる():
    home = QueryFactory.from_dataset(_dataset(kinds=(6, 1, 1)), HOME_ONLY, seed=7)
    spec = _dataset().spec()
    pubkeys = {spec.key(index).pubkey for index in range(700)}
    sizes = set()
    for query in map(home.build, range(500)):
        parse_filter(query.filter)
        assert query.type == "home"
        assert set(query.filter) == {"authors", "kinds", "limit", "since"}
        authors = query.filter["authors"]
        assert 100 <= len(set(authors)) == len(authors) <= 500 and set(authors) <= pubkeys
        assert query.filter["kinds"] == [1, 6]
        assert query.filter["limit"] == query.limit == 20
        assert query.filter["since"] == CREATED_AT - 14_400
        sizes.add(len(authors))
    assert len(sizes) > 50


def test_home_は公開鍵が少ないデータセットでは全員を指定する():
    small = QueryFactory.from_dataset(_dataset(authors=3), HOME_ONLY, seed=0)
    assert all(len(set(q.filter["authors"])) == 3 for q in _of_type(small, "home", 200))


@pytest.mark.parametrize(
    ("created_at", "home_window", "since"),
    [
        (CREATED_AT, 0, CREATED_AT),
        (CREATED_AT, SPREAD * 2, CREATED_AT - SPREAD * 2),
        (CREATED_AT, CREATED_AT + 1, 0),
        (1000, 14_400, 0),
    ],
)
def test_home_の_since_は最新時刻から指定秒数を引いた値で_0_未満にならない(
    created_at, home_window, since
):
    dataset = _dataset(created_at=created_at)
    home = QueryFactory.from_dataset(dataset, HOME_ONLY, seed=0, home_window=home_window)
    query = home.build(0)
    assert query.filter["since"] == since
    parse_filter(query.filter)


def test_latest_は著者_1_人の最新_1_件を求める():
    latest = QueryFactory.from_dataset(_dataset(), (("latest", 1.0),), seed=3)
    spec = _dataset().spec()
    pubkeys = {spec.key(index).pubkey for index in range(700)}
    queries = [latest.build(number) for number in range(50)]
    assert {query.type for query in queries} == {"latest"}
    assert all(set(query.filter) == {"authors", "limit"} for query in queries)
    assert all(query.filter["limit"] == query.limit == 1 for query in queries)
    chosen = {pubkey for query in queries for pubkey in query.filter["authors"]}
    assert len(chosen) > 25 and chosen <= pubkeys
    assert all(len(query.filter["authors"]) == 1 for query in queries)


def test_home_window_の引数を解析する():
    assert build_parser().parse_args([]).home_window == 14_400
    assert build_parser().parse_args(["--home-window", "0"]).home_window == 0
    assert build_parser().parse_args(["--home-window", "3600"]).home_window == 3600


def test_ids_of_the_dataset_are_those_of_the_signed_events(factory):
    spec = _dataset().spec()
    built = [event.id for event in build_events(spec, range(300))]
    assert [event_id(spec, number) for number in range(300)] == built
    assert sorted(factory.ids) == sorted(built)


def test_events_without_spread_are_unchanged():
    spec = Spec("run", authors=3, tags=3, kinds=(1, 7), content_bytes=40, created_at=CREATED_AT)
    assert [event.id for event in build_events(spec, range(3))] == [
        "a0c451672377cb5e477c2dedeb194504def6b16aa600a13fbf3e1a5b3731b114",
        "260c7446b656aaf7b5bd59c6a33e075cbbbe58d330a6d62a4952c75c3afbb63c",
        "93eb5fabe59973c02aa1f20d204e0d7f89df301a940208e978181c174e7f5dfa",
    ]


def test_spread_moves_created_at_into_the_past_and_keeps_the_other_fields():
    together = _dataset(created_at_spread=0).spec()
    spread = _dataset().spec()
    events = [
        [json.loads(event.message)[1] for event in build_events(spec, range(200))]
        for spec in (together, spread)
    ]
    assert {event["created_at"] for event in events[0]} == {CREATED_AT}
    ages = [CREATED_AT - event["created_at"] for event in events[1]]
    assert 0 <= min(ages) < SPREAD // 10 and SPREAD * 9 // 10 < max(ages) <= SPREAD
    for before, after in zip(*events, strict=True):
        for name in ("pubkey", "kind", "tags", "content"):
            assert before[name] == after[name]


@pytest.mark.parametrize("events", [0, 300])
@pytest.mark.parametrize("spread", [0, SPREAD])
def test_random_の順序では固定した_id_を生成する(spread, events):
    spec = Spec(
        "fixed",
        authors=5,
        tags=4,
        kinds=(1, 6, 7),
        content_bytes=60,
        created_at=CREATED_AT,
        created_at_spread=spread,
        events=events,
    )
    assert [event_id(spec, number) for number in RANDOM_ORDER_NUMBERS] == RANDOM_ORDER_IDS[spread]


def _signed(spec, numbers):
    return [json.loads(event.message)[1] for event in build_events(spec, numbers)]


@pytest.mark.parametrize(("events", "spread"), [(300, SPREAD), (300, 7), (2, SPREAD)])
def test_ascending_では番号順に_created_at_が単調非減少になる(events, spread):
    spec = _dataset(created_at_order="ascending", events=events, created_at_spread=spread).spec()
    times = [event["created_at"] for event in _signed(spec, range(events))]
    assert times == sorted(times)
    assert times[0] == CREATED_AT - spread and times[-1] == CREATED_AT


def test_ascending_の総件数以上の番号と総件数_1_は最も新しい時刻になる():
    spec = _dataset(created_at_order="ascending", events=10).spec()
    assert {event["created_at"] for event in _signed(spec, range(10, 13))} == {CREATED_AT}
    single = _dataset(created_at_order="ascending", events=1).spec()
    assert [event["created_at"] for event in _signed(single, range(2))] == [CREATED_AT] * 2


def test_ascending_でも_created_at_以外のフィールドは_random_と同じになる():
    random_order = _signed(_dataset().spec(), range(200))
    ascending = _signed(_dataset(created_at_order="ascending").spec(), range(200))
    for before, after in zip(random_order, ascending, strict=True):
        for name in ("pubkey", "kind", "tags", "content"):
            assert before[name] == after[name]


def test_ascending_のデータセットの_id_は署名したイベントの_id_と一致する():
    dataset = _dataset(created_at_order="ascending")
    spec = dataset.spec()
    built = [event.id for event in build_events(spec, range(300))]
    assert [event_id(spec, number) for number in range(300)] == built
    factory = QueryFactory.from_dataset(dataset, DEFAULT_WEIGHTS, seed=7)
    assert sorted(factory.ids) == sorted(built)


def test_events_added_during_queries_do_not_repeat_the_dataset():
    spec = _dataset().spec()
    more = Spec(**{**vars(spec), "batch": "later"})
    first, second = build_events(spec, range(20)), build_events(more, range(20))
    assert not {event.id for event in first} & {event.id for event in second}
    assert {event.pubkey for event in second} <= {spec.key(i).pubkey for i in range(700)}


def test_dataset_survives_a_round_trip(tmp_path):
    path = tmp_path / "nested" / "dataset.json"
    _dataset().save(path)
    assert Dataset.load(path) == _dataset()


@pytest.mark.parametrize(
    "change",
    [
        {"format": 2},
        {"run_id": 1},
        {"authors": 0},
        {"events": "300"},
        {"kinds": []},
        {"kinds": [70000]},
        {"tags": None},
        {"created_at": -1},
        {"created_at_order": "descending"},
        {"created_at_order": None},
        {"created_at_order": ["ascending"]},
    ],
)
def test_a_bad_dataset_is_refused(tmp_path, change):
    path = tmp_path / "dataset.json"
    _dataset().save(path)
    raw = json.loads(path.read_text(encoding="utf-8"))
    path.write_text(json.dumps({**raw, **change}), encoding="utf-8")
    with pytest.raises(SetupError):
        Dataset.load(path)


@pytest.mark.parametrize("order", CREATED_AT_ORDERS)
def test_データセット定義の保存と読み込みで_created_at_order_を保持する(tmp_path, order):
    path = tmp_path / "dataset.json"
    _dataset(created_at_order=order).save(path)
    assert json.loads(path.read_text(encoding="utf-8"))["created_at_order"] == order
    loaded = Dataset.load(path)
    assert loaded == _dataset(created_at_order=order)
    assert (loaded.spec().created_at_order, loaded.spec().events) == (order, 300)


def test_created_at_order_の無いデータセット定義は_random_として読み込む(tmp_path):
    path = tmp_path / "dataset.json"
    _dataset().save(path)
    raw = json.loads(path.read_text(encoding="utf-8"))
    del raw["created_at_order"]
    path.write_text(json.dumps(raw), encoding="utf-8")
    assert raw["format"] == 1
    assert Dataset.load(path) == _dataset(created_at_order="random")


@pytest.mark.parametrize("text", [None, "", "[]", "{}", '{"format": 1}'])
def test_an_unreadable_dataset_is_refused(tmp_path, text):
    path = tmp_path / "dataset.json"
    if text is not None:
        path.write_text(text, encoding="utf-8")
    with pytest.raises(SetupError):
        Dataset.load(path)


def test_samples_are_taken_at_the_interval_and_up_to_the_capacity():
    every_third = Sampler(3)
    capped = Sampler(1, capacity=4)
    off = Sampler(0)
    for number in range(10):
        for sampler in (every_third, capped, off):
            sampler.offer({}, str(number).encode())
    assert [data for _, data in every_third.samples] == [b"0", b"3", b"6", b"9"]
    assert [data for _, data in capped.samples] == [b"0", b"1", b"2", b"3"]
    assert off.samples == []


def test_samples_are_checked_against_their_filter():
    key = Key.from_label("sabotenic-test-sampler")
    event = make_event(key, kind=1, tags=[["t", "a"]], created_at=CREATED_AT)
    message = to_json(["EVENT", "q0", event]).encode()
    sampler = Sampler(1)
    sampler.offer({"authors": [key.pubkey], "#t": ["a"]}, message)
    sampler.offer({"ids": [event["id"]]}, message)
    sampler.offer({"kinds": [2]}, message)
    sampler.offer({"#t": ["b"]}, message)
    sampler.offer({"since": CREATED_AT + 1}, message)
    sampler.offer({"kinds": [1]}, b'["EVENT","q0"]')
    sampler.offer({"kinds": [1]}, b"not json")
    assert sampler.verify() == (7, 5)


def test_results_of_processes_are_merged_from_all_values():
    fast, slow = QueryStats(), QueryStats()
    for stats, latency, count in ((fast, 0.001, 9), (slow, 0.101, 1)):
        of_type = stats.of_type("tag")
        of_type.sent = of_type.eose = count
        of_type.events = count * 2
        of_type.eose_latency = [latency] * count
        stats.closed_reasons["error: x"] = 1
        stats.last_response = 10.0 + latency
    merged = QueryStats()
    merged.add(fast)
    merged.add(slow)
    report = build_query_report(merged, 0.1)
    assert report["sent"] == report["eose"] == 10 and report["events"] == 20
    assert report["latency_ms"]["eose"]["p50"] == 1.0
    assert report["latency_ms"]["eose"]["p99"] == 101.0
    assert report["types"]["tag"]["latency_ms"]["eose"]["mean"] == 11.0
    assert report["closed_reasons"] == {"error: x": 2}
    assert report["per_second"]["queries"] == 1.0


@pytest.mark.parametrize(
    ("publishers", "processes", "count"), [(2, 1, 11), (5, 3, 23), (8, 3, 2000), (3, 8, 2)]
)
def test_each_event_to_fill_belongs_to_one_process(publishers, processes, count):
    config = Config(url="", publishers=publishers, processes=processes, fill=True)
    shards = split(config)
    assert len(shards) == min(processes, publishers)
    handed_out = [list(numbers_of_shard(config, shard, count)) for shard in shards]
    assert sorted(number for part in handed_out for number in part) == list(range(count))
    for shard, part in zip(shards, handed_out, strict=True):
        assert {number % publishers for number in part} <= set(shard.publishers(config))


def test_shards_count_only_the_connections_that_are_used():
    queries_only = Config(
        url="", queries=DEFAULT_WEIGHTS, query_connections=3, connections=100, processes=8
    )
    shards = split(queries_only)
    assert len(shards) == 3
    assert all(not s.subscribers(queries_only) and not s.publishers(queries_only) for s in shards)
    assert sorted(n for s in shards for n in s.queriers(queries_only)) == [0, 1, 2]
    both = Config(
        url="", queries=DEFAULT_WEIGHTS, query_connections=3, with_publish=True, processes=8
    )
    assert len(split(both)) == 8
    assert sorted(n for s in split(both) for n in s.subscribers(both)) == list(range(10))


def _fill(url, path, **overrides):
    values = {
        "fill": True,
        "dataset": str(path),
        "events": 2000,
        "authors": 50,
        "tags": 20,
        "content_bytes": 40,
        "created_at_spread": SPREAD,
        "publishers": 3,
        "sign_processes": 1,
    }
    return Config(url=url, **{**values, **overrides})


def _query(url, path, **overrides):
    values = {
        "queries": DEFAULT_WEIGHTS,
        "dataset": str(path),
        "query_connections": 4,
        "query_rate": 0,
        "query_count": 120,
        "query_in_flight": 2,
        "query_sample": 1,
    }
    return Config(url=url, **{**values, **overrides})


def _assert_queries_found_what_they_should(report, config):
    queries = report["queries"]
    assert report["errors"]["total"] == 0, (report["errors"], queries)
    assert queries["sent"] == queries["eose"] == config.query_count
    assert queries["closed"] == queries["unanswered"] == queries["over_limit"] == 0
    assert queries["checked"] == queries["events"] > 0
    assert queries["mismatched"] == 0
    assert set(queries["types"]) == {name for name, _ in config.queries}
    for name, each in queries["types"].items():
        assert each["latency_ms"]["eose"]["count"] == each["eose"] > 0, name
        assert each["latency_ms"]["first_event"]["count"] == each["eose"] - each["empty"], name
        if name == "miss":
            assert each["events"] == each["bytes"] == 0
        else:
            assert each["empty"] == 0 and each["events"] > 0 and each["bytes"] > 0, name
    assert queries["latency_ms"]["eose"]["count"] == queries["eose"]
    assert queries["per_second"]["queries"] > 0 and queries["per_second"]["events"] > 0


@pytest.mark.parametrize("order", CREATED_AT_ORDERS)
@pytest.mark.parametrize("processes", [1, 3])
async def test_fill_then_query(tmp_path, processes, order):
    path = tmp_path / "dataset.json"
    with spawn_refrelay() as url:
        filled = await run(_fill(url, path, processes=processes, created_at_order=order))
        assert filled["errors"]["total"] == 0, filled["errors"]
        assert filled["processes"] == processes
        assert filled["events"]["sent"] == filled["events"]["accepted"] == 2000
        assert filled["latency_ms"]["ok"]["count"] == 2000
        assert filled["per_second"]["ok"] > 0
        config = _query(url, path, processes=processes)
        report = await run(config)
    dataset = Dataset.load(path)
    assert dataset.events == 2000 and dataset.created_at_spread == SPREAD
    assert dataset.created_at_order == order
    assert report["processes"] == processes
    assert report["queries"]["dataset_events"] == 2000
    assert report["events"]["prepared"] == report["deliveries"]["expected"] == 0
    _assert_queries_found_what_they_should(report, config)
    factory = QueryFactory.from_dataset(dataset, DEFAULT_WEIGHTS, seed=0)
    built = [factory.build(number) for number in range(120)]
    types = report["queries"]["types"]
    assert {name: each["sent"] for name, each in types.items()} == Counter(q.type for q in built)
    assert types["ids"]["events"] == sum(len(q.filter["ids"]) for q in built if q.type == "ids")


@pytest.mark.parametrize("order", CREATED_AT_ORDERS)
@pytest.mark.parametrize("processes", [1, 3])
async def test_投入してから_home_を含むクエリを実行する(tmp_path, processes, order):
    path = tmp_path / "dataset.json"
    with spawn_refrelay() as url:
        filled = await run(_fill(url, path, kinds=(1, 6), created_at_order=order))
        assert filled["errors"]["total"] == 0, filled["errors"]
        config = _query(url, path, queries=(*DEFAULT_WEIGHTS, ("home", 25.0)), processes=processes)
        report = await run(config)
    assert report["processes"] == processes
    _assert_queries_found_what_they_should(report, config)
    home = report["queries"]["types"]["home"]
    assert home["events"] == 20 * home["sent"]


@pytest.mark.parametrize("processes", [1, 3])
async def test_home_window_の値が_req_の_since_に反映される(tmp_path, processes):
    filters = []

    def answer(message):
        if message[0] != "REQ":
            return []
        filters.append(message[2])
        return [["EOSE", message[1]]]

    async with _scripted_relay(answer) as url:
        config = _query(
            url,
            _saved(tmp_path),
            queries=HOME_ONLY,
            query_count=12,
            home_window=600,
            processes=processes,
        )
        report = await run(config)
    assert report["errors"]["total"] == 0, report["errors"]
    assert report["processes"] == processes
    assert report["config"]["home_window"] == 600
    assert len(filters) == 12
    assert {filter_["since"] for filter_ in filters} == {CREATED_AT - 600}


async def test_processes_get_the_same_answers_as_one(tmp_path):
    path = tmp_path / "dataset.json"
    with spawn_refrelay() as url:
        await run(_fill(url, path))
        reports = [await run(_query(url, path, processes=n)) for n in (1, 3)]
    alone, split_up = (
        {
            name: (each["sent"], each["events"], each["bytes"])
            for name, each in report["queries"]["types"].items()
        }
        for report in reports
    )
    assert alone == split_up


async def test_fill_signs_in_a_pool_of_processes(tmp_path, monkeypatch):
    monkeypatch.setattr(fill_module, "PARALLEL_SIGNING_THRESHOLD", 10)
    monkeypatch.setattr(fill_module, "POOL_CHUNK_SIZE", 70)
    path = tmp_path / "dataset.json"
    with spawn_refrelay() as url:
        report = await run(_fill(url, path, events=1000, sign_processes=2, created_at_spread=0))
        assert report["errors"]["total"] == 0, report["errors"]
        assert report["events"]["accepted"] == 1000
        answered = await run(
            _query(url, path, queries=(("ids", 1.0),), query_count=20, query_connections=2)
        )
    assert answered["errors"]["total"] == 0, answered["errors"]
    assert answered["queries"]["events"] == sum(
        len(query.filter["ids"])
        for query in map(
            QueryFactory.from_dataset(Dataset.load(path), (("ids", 1.0),), 0).build, range(20)
        )
    )


async def test_queries_follow_the_rate(tmp_path):
    path = tmp_path / "dataset.json"
    with spawn_refrelay() as url:
        await run(_fill(url, path, events=500))
        report = await run(_query(url, path, query_count=0, query_rate=50, duration=1))
    assert report["errors"]["total"] == 0, report["errors"]
    assert report["queries"]["sent"] == report["queries"]["eose"] == 50
    assert report["queries"]["send_lag_ms"]["count"] == 50
    assert report["elapsed_s"] >= 49 / 50


async def test_queries_without_rate_or_count_stop_at_the_duration(tmp_path):
    path = tmp_path / "dataset.json"
    with spawn_refrelay() as url:
        await run(_fill(url, path, events=500))
        report = await run(_query(url, path, query_count=0, duration=0.5))
    assert report["errors"]["total"] == 0, report["errors"]
    assert report["queries"]["sent"] == report["queries"]["eose"] > 0
    assert report["queries"]["send_lag_ms"] == {"count": 0}
    assert 0.5 <= report["elapsed_s"] < 10


@pytest.mark.parametrize("processes", [1, 3])
async def test_queries_while_publishing(tmp_path, processes):
    path = tmp_path / "dataset.json"
    with spawn_refrelay() as url:
        await run(_fill(url, path, events=500))
        config = _query(
            url,
            path,
            with_publish=True,
            processes=processes,
            connections=3,
            publishers=2,
            filter="all",
            rate=60,
            duration=1,
            content_bytes=40,
            query_count=60,
        )
        report = await run(config)
    assert report["errors"]["total"] == 0, (report["errors"], report["queries"])
    assert report["events"]["sent"] == report["events"]["accepted"] == 60
    assert report["deliveries"] == {"expected": 180, "received": 180, "foreign": 0}
    assert report["queries"]["sent"] == report["queries"]["eose"] == 60
    assert report["queries"]["mismatched"] == 0 < report["queries"]["checked"]


async def test_publishing_without_queries_reports_as_before():
    with spawn_refrelay() as url:
        report = await run(Config(url=url, connections=1, rate=20, duration=0.5, sign_processes=1))
    assert "queries" not in report
    assert set(report["errors"]) == {
        "total",
        "rejected",
        "no_reply",
        "missing_deliveries",
        "duplicate_deliveries",
        "notice",
        "closed",
        "connection",
    }


@contextlib.asynccontextmanager
async def _scripted_relay(replies_to):
    async def handle(websocket):
        async for data in websocket:
            replies = replies_to(json.loads(data))
            if replies is None:
                await websocket.close()
                return
            for reply in replies:
                await websocket.send(to_json(reply))

    async with serve(handle, "127.0.0.1", 0) as server:
        yield f"ws://127.0.0.1:{server.sockets[0].getsockname()[1]}"


def _saved(tmp_path, **overrides):
    path = tmp_path / "dataset.json"
    _dataset(**overrides).save(path)
    return path


async def test_closed_and_notice_are_counted_with_their_reasons(tmp_path):
    def refuse(message):
        if message[0] != "REQ":
            return []
        if int(message[1][1:]) % 2:
            return [["NOTICE", "rate-limited: too many requests"], ["EOSE", message[1]]]
        return [["CLOSED", message[1], "rate-limited: too many requests", "100"]]

    async with _scripted_relay(refuse) as url:
        report = await run(_query(url, _saved(tmp_path), query_count=20))
    queries = report["queries"]
    assert queries["closed"] == 10 and queries["eose"] == 10 and queries["unanswered"] == 0
    assert queries["closed_reasons"] == {"rate-limited: too many requests": 10}
    assert queries["notice_reasons"] == {"rate-limited: too many requests": 10}
    assert report["errors"]["closed"] == report["errors"]["notice"] == 10
    assert report["errors"]["total"] == 20


async def test_too_many_and_wrong_events_are_found(tmp_path):
    stranger = make_event(Key.from_label("sabotenic-test-stranger"), created_at=CREATED_AT)

    def too_many(message):
        if message[0] != "REQ":
            return []
        events = [["EVENT", message[1], stranger]] * 21
        return [*events, ["EOSE", message[1]]]

    async with _scripted_relay(too_many) as url:
        report = await run(_query(url, _saved(tmp_path), queries=(("author", 1.0),), query_count=4))
    assert report["queries"]["over_limit"] == 4
    assert report["queries"]["mismatched"] == report["queries"]["checked"] == 84
    assert report["errors"]["query_over_limit"] == 4
    assert report["errors"]["query_mismatched"] == 84


async def test_a_relay_that_never_answers_does_not_hang_the_run(tmp_path):
    async with _scripted_relay(lambda message: []) as url:
        report = await run(
            _query(url, _saved(tmp_path), query_count=50, query_in_flight=1, drain_timeout=0.2)
        )
    assert report["queries"]["sent"] == report["queries"]["unanswered"] == 4
    assert report["errors"]["query_unanswered"] == 4


async def test_a_connection_closed_by_the_relay_is_counted(tmp_path):
    async with _scripted_relay(lambda message: None) as url:
        report = await run(_query(url, _saved(tmp_path), query_count=50, drain_timeout=0.5))
    assert report["errors"]["connection"] == 4
    assert report["queries"]["unanswered"] == report["queries"]["sent"] > 0
    assert report["queries"]["eose"] == 0


async def test_refused_events_are_counted_while_filling(tmp_path):
    def every_other(message):
        accepted = int(message[1]["content"].split()[1]) % 2 == 0
        reason = "" if accepted else "rate-limited: too many events"
        return [["OK", message[1]["id"], accepted, reason]]

    path = tmp_path / "dataset.json"
    async with _scripted_relay(every_other) as url:
        report = await run(_fill(url, path, events=40))
    assert report["events"]["accepted"] == 20
    assert report["events"]["rejected"] == {"rate-limited": 20}
    assert report["errors"]["total"] == report["errors"]["rejected"] == 20
    assert Dataset.load(path).events == 40


async def test_filling_fails_when_nothing_is_accepted(tmp_path):
    def refuse(message):
        return [["OK", message[1]["id"], False, "blocked: no"]]

    path = tmp_path / "dataset.json"
    async with _scripted_relay(refuse) as url:
        with pytest.raises(SetupError, match="イベントが 1 件も受理されなかった"):
            await run(_fill(url, path, events=10))
    assert not path.exists()


async def test_events_without_reply_are_counted_while_filling(tmp_path):
    def first_only(message):
        number = int(message[1]["content"].split()[1])
        return [["OK", message[1]["id"], True, ""]] if number == 0 else []

    path = tmp_path / "dataset.json"
    async with _scripted_relay(first_only) as url:
        report = await run(_fill(url, path, events=40, in_flight=2, drain_timeout=0.2))
    assert report["events"]["accepted"] == 1
    assert report["errors"]["no_reply"] == report["events"]["sent"] - 1
    assert report["errors"]["unsent"] == 40 - report["events"]["sent"] > 0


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


def test_command_line_fills_and_then_queries(tmp_path):
    dataset, output = tmp_path / "dataset.json", tmp_path / "report.json"
    with spawn_refrelay() as url:
        common = ("--url", url, "--dataset", str(dataset), "--output", str(output))
        filled = _cli(*common, "--fill", "--events", "300", "--authors", "10")
        assert filled.returncode == 0, filled.stderr
        assert json.loads(output.read_text(encoding="utf-8"))["events"]["accepted"] == 300
        queried = _cli(
            *common,
            "--queries",
            "author=2,tag",
            "--query-count",
            "30",
            "--query-rate",
            "0",
            "--query-connections",
            "2",
        )
    assert queried.returncode == 0, queried.stderr
    report = json.loads(output.read_text(encoding="utf-8"))
    assert report["config"]["queries"] == [["author", 2.0], ["tag", 1.0]]
    assert report["queries"]["eose"] == 30 and report["errors"]["total"] == 0
    assert set(report["queries"]["types"]) == {"author", "tag"}


@pytest.mark.parametrize(
    ("arguments", "explanation"),
    [
        (["--fill"], "--dataset の指定が必要"),
        (["--queries", "mix"], "--dataset の指定が必要"),
        (["--fill", "--queries", "mix", "--dataset", "d.json"], "同時には指定できない"),
        (["--with-publish"], "--queries と併用する必要がある"),
        (["--dataset", "d.json"], "--fill または --queries と併用する必要がある"),
        (["--queries", "search", "--dataset", "d.json"], "未知のクエリ種別"),
        (["--created-at-spread", "-1"], "0 以上の整数を指定する"),
        (["--home-window", "-1"], "--home-window: 0 以上の整数を指定する"),
        (["--created-at-order", "descending"], "invalid choice"),
        (
            ["--created-at-order", "ascending", "--created-at-spread", "10"],
            "ascending は --fill と併用する必要がある",
        ),
        (
            ["--queries", "mix", "--dataset", "d.json", "--created-at-order", "ascending"],
            "ascending は --fill と併用する必要がある",
        ),
        (
            ["--fill", "--dataset", "d.json", "--created-at-order", "ascending"],
            "1 以上の --created-at-spread の指定が必要",
        ),
        (
            [
                "--fill",
                "--dataset",
                "d.json",
                "--created-at-order",
                "ascending",
                "--created-at-spread",
                "0",
            ],
            "1 以上の --created-at-spread の指定が必要",
        ),
    ],
)
def test_command_line_refuses_arguments_that_do_not_fit(arguments, explanation):
    result = _cli("--url", "ws://127.0.0.1:1", *arguments)
    assert result.returncode == 2
    assert explanation in result.stderr


def test_command_line_refuses_to_query_a_remote_relay():
    result = _cli("--url", "wss://relay.example.invalid", "--queries", "mix", "--dataset", "d")
    assert result.returncode == 2
    assert "--allow-remote" in result.stderr


def test_command_line_fails_without_the_dataset_file(tmp_path):
    missing = str(tmp_path / "missing.json")
    result = _cli("--url", "ws://127.0.0.1:1", "--queries", "mix", "--dataset", missing)
    assert result.returncode == 1, result.stderr
    assert "データセット定義の読み込みに失敗した" in result.stderr


def test_queries_of_generated_datasets_match_their_events():
    dataset = _dataset(authors=5, events=2000)
    events = [json.loads(event.message)[1] for event in build_events(dataset.spec(), range(2000))]
    factory = QueryFactory.from_dataset(dataset, DEFAULT_WEIGHTS, seed=1)
    for query in map(factory.build, range(200)):
        found = [event for event in events if matches(parse_filter(query.filter), event)]
        assert bool(found) == (query.type != "miss"), query
