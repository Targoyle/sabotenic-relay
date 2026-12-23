import pytest

from ..refrelay.filters import FilterError, matches, parse_filter
from ..refrelay.store import (
    KindClass,
    Store,
    classify,
    is_expired,
    is_gift_wrap_for,
    is_protected,
    parse_address,
)

ALICE = "a" * 64
BOB = "b" * 64
NOW = 1_000_000


def unsigned_event(number, *, pubkey=ALICE, kind=1, created_at=100, tags=()):
    return {
        "id": f"{number:064x}",
        "pubkey": pubkey,
        "created_at": created_at,
        "kind": kind,
        "tags": [list(tag) for tag in tags],
        "content": "",
        "sig": "",
    }


def add(store, *events):
    return [store.add(e, NOW) for e in events]


def stored(store, **filter_):
    return [int(e["id"], 16) for e in store.query([parse_filter(filter_)], NOW)]


@pytest.mark.parametrize(
    ("kind", "expected"),
    [
        (0, KindClass.REPLACEABLE),
        (1, KindClass.REGULAR),
        (3, KindClass.REPLACEABLE),
        (4, KindClass.REGULAR),
        (9999, KindClass.REGULAR),
        (10000, KindClass.REPLACEABLE),
        (19999, KindClass.REPLACEABLE),
        (20000, KindClass.EPHEMERAL),
        (29999, KindClass.EPHEMERAL),
        (30000, KindClass.ADDRESSABLE),
        (39999, KindClass.ADDRESSABLE),
        (40000, KindClass.REGULAR),
    ],
)
def test_classify(kind, expected):
    assert classify(kind) is expected


def test_query_order_limit_and_union():
    store = Store()
    add(
        store,
        unsigned_event(3, created_at=10),
        unsigned_event(2, created_at=20),
        unsigned_event(1, created_at=20),
        unsigned_event(4, pubkey=BOB, created_at=30),
    )
    assert stored(store) == [4, 1, 2, 3]
    assert stored(store, limit=2) == [4, 1]
    assert stored(store, limit=0) == []
    filters = [parse_filter({"authors": [ALICE], "limit": 1}), parse_filter({"ids": []})]
    assert [int(e["id"], 16) for e in store.query(filters, NOW)] == [1]
    assert store.count([parse_filter({"limit": 1}), parse_filter({"authors": [BOB]})], NOW) == 4


@pytest.mark.parametrize("kind", [0, 10000, 30000])
def test_replacement(kind):
    store = Store()
    first = unsigned_event(5, kind=kind, created_at=10)
    assert add(store, first)[0].broadcast
    older = add(store, unsigned_event(1, kind=kind, created_at=9))[0]
    assert older.accepted and not older.broadcast
    assert not add(store, unsigned_event(6, kind=kind, created_at=10))[0].broadcast
    assert add(store, unsigned_event(4, kind=kind, created_at=10))[0].broadcast
    assert stored(store) == [4]
    add(store, unsigned_event(9, kind=kind, created_at=11))
    assert stored(store) == [9]


def test_addressable_uses_first_d_value():
    store = Store()
    add(
        store,
        unsigned_event(1, kind=30000, created_at=1, tags=[["d", "x"], ["d", "y"]]),
        unsigned_event(2, kind=30000, created_at=2, tags=[["d", "y"]]),
        unsigned_event(3, kind=30000, created_at=3),
        unsigned_event(4, kind=30000, created_at=4, tags=[["d", ""]]),
        unsigned_event(5, kind=30000, created_at=5, tags=[["d", "x"]]),
    )
    assert stored(store) == [5, 4, 2]


def test_ephemeral_and_duplicate():
    store = Store()
    ephemeral, regular = unsigned_event(1, kind=20000), unsigned_event(2)
    first, second = add(store, ephemeral, regular)
    assert first.broadcast and second.broadcast
    again = add(store, regular)[0]
    assert again.accepted and again.message.startswith("duplicate:") and not again.broadcast
    assert stored(store) == [2]


def deletion(number, *targets, pubkey=ALICE, created_at=200):
    tags = [["e", f"{t:064x}"] if isinstance(t, int) else ["a", t] for t in targets]
    return unsigned_event(number, pubkey=pubkey, kind=5, created_at=created_at, tags=tags)


def test_deletion_by_id():
    store = Store()
    add(store, unsigned_event(1), unsigned_event(2, pubkey=BOB), deletion(3, 1, 2, 4))
    assert stored(store) == [3, 2]
    assert not add(store, unsigned_event(1))[0].accepted
    assert not add(store, unsigned_event(4))[0].accepted
    assert add(store, unsigned_event(4, pubkey=BOB))[0].accepted
    add(store, deletion(5, 3))
    assert 3 in stored(store)


def test_deletion_by_id_does_not_block_a_later_deletion_request():
    store = Store()
    add(store, deletion(1, 2))
    assert add(store, deletion(2, 1))[0].accepted


def test_deletion_by_address():
    store = Store()
    tags = [["d", "s"]]
    add(store, unsigned_event(1, kind=30000, created_at=100, tags=tags))
    add(store, deletion(2, f"30000:{ALICE}:s", created_at=200))
    assert stored(store, kinds=[30000]) == []
    assert not add(store, unsigned_event(3, kind=30000, created_at=200, tags=tags))[0].accepted
    assert add(store, unsigned_event(4, kind=30000, created_at=201, tags=tags))[0].accepted
    add(store, deletion(5, f"30000:{ALICE}:s", created_at=50))
    assert stored(store, kinds=[30000]) == [4]


@pytest.mark.parametrize(
    ("value", "expected"),
    [
        (f"30000:{ALICE}:a:b", (30000, ALICE, "a:b")),
        (f"10000:{ALICE}:", (10000, ALICE, "")),
        (f"10000:{ALICE}:x", None),
        (f"1:{ALICE}:", None),
        (f"30000:{ALICE}", None),
        ("30000:abc:x", None),
        (f"x:{ALICE}:", None),
        (f"99999:{ALICE}:", None),
    ],
)
def test_parse_address(value, expected):
    assert parse_address(value) == expected


RELAY = "wss://relay.example"


def vanish(number, *relays, pubkey=ALICE, created_at=200):
    tags = [["relay", relay] for relay in relays]
    return unsigned_event(number, pubkey=pubkey, kind=62, created_at=created_at, tags=tags)


@pytest.mark.parametrize("relay", ["ALL_RELAYS", RELAY, "wss://Relay.Example:443/"])
def test_vanish_removes_everything_the_author_wrote_until_then(relay):
    store = Store([RELAY])
    old = [unsigned_event(1), unsigned_event(2, kind=0), deletion(3, 9, created_at=150)]
    add(store, *old, unsigned_event(4, created_at=201), unsigned_event(5, pubkey=BOB))
    assert add(store, vanish(6, "wss://other.example", relay))[0].accepted
    assert stored(store) == [4, 6, 5]
    assert not any(result.accepted for result in add(store, *old, unsigned_event(9)))
    assert not add(store, unsigned_event(7, created_at=200))[0].accepted
    assert add(store, unsigned_event(8, created_at=202))[0].accepted


@pytest.mark.parametrize("relay", ["wss://other.example", "all_relays", "relay.example", ""])
def test_vanish_from_another_relay_has_no_effect(relay):
    store = Store([RELAY])
    add(store, unsigned_event(1))
    assert add(store, vanish(2, relay))[0].accepted
    assert stored(store, kinds=[1]) == [1]


def test_vanish_without_relay_tag_is_refused():
    store = Store([RELAY])
    add(store, unsigned_event(1))
    result = add(store, vanish(2))[0]
    assert not result.accepted and result.message.startswith("invalid:")
    assert stored(store) == [1]


def test_older_vanish_does_not_shorten_a_newer_one():
    store = Store([RELAY])
    add(store, vanish(1, RELAY, created_at=300), vanish(2, RELAY, created_at=100))
    assert not add(store, unsigned_event(3, created_at=250))[0].accepted


def test_vanish_is_not_undone_by_a_deletion_request():
    store = Store([RELAY])
    add(store, unsigned_event(1), vanish(2, RELAY), deletion(3, 2, created_at=300))
    assert stored(store) == [3, 2]
    assert not add(store, unsigned_event(1))[0].accepted


def test_vanish_removes_gift_wraps_addressed_to_the_author():
    def wrap(number, recipient, created_at):
        tags = [["p", recipient]]
        return unsigned_event(number, pubkey="c" * 64, kind=1059, created_at=created_at, tags=tags)

    to_alice, future, to_bob = wrap(1, ALICE, 100), wrap(2, ALICE, 900), wrap(3, BOB, 100)
    assert is_gift_wrap_for(to_alice, ALICE) and not is_gift_wrap_for(to_bob, ALICE)
    store = Store([RELAY])
    add(store, to_alice, future, to_bob, vanish(4, RELAY))
    assert stored(store, kinds=[1059]) == [3]
    assert not any(result.accepted for result in add(store, to_alice, future))
    assert add(store, wrap(5, ALICE, 100))[0].accepted


def test_expiration():
    expiring = unsigned_event(1, tags=[["expiration", str(NOW + 1)]])
    assert not is_expired(expiring, NOW)
    assert is_expired(expiring, NOW + 1)
    assert not is_expired(unsigned_event(1, tags=[["expiration", "soon"]]), NOW)
    store = Store()
    add(store, expiring)
    assert not add(store, unsigned_event(2, tags=[["expiration", str(NOW)]]))[0].accepted
    assert store.query([parse_filter({})], NOW + 1) == []
    assert store.count([parse_filter({})], NOW + 1) == 0


@pytest.mark.parametrize(
    ("tags", "expected"),
    [
        ([["-"]], True),
        ([["t", "x"], [], ["-", "extra"]], True),
        ([], False),
        ([[]], False),
        ([["--"], ["t", "-"], ["", "-"]], False),
    ],
)
def test_protected_events_are_refused(tags, expected):
    event = unsigned_event(1, tags=tags)
    assert is_protected(event) is expected
    store = Store()
    result = add(store, event)[0]
    assert result.accepted is not expected
    assert result.message.startswith("blocked:") is expected
    assert stored(store) == ([] if expected else [1])


@pytest.mark.parametrize(
    ("kind", "content", "expected"),
    [
        (6, '{"tags":[["-"]]}', True),
        (16, '{"kind":1,"tags":[["t","x"],["-","extra"]]}', True),
        (1, '{"tags":[["-"]]}', False),
        (6, "", False),
        (6, "[" * 100_000, False),
        (6, '{"tags":[["t","-"],[],"-",["--"]]}', False),
        (6, '{"tags":"-"}', False),
        (6, '[["-"]]', False),
        (6, "1" * 5000, False),
    ],
)
def test_reposts_embedding_protected_events_are_refused(kind, content, expected):
    store = Store()
    result = add(store, {**unsigned_event(1, kind=kind), "content": content})[0]
    assert result.accepted is not expected
    assert result.message.startswith("blocked:") is expected


def test_matches_tags_by_name_and_first_value():
    target = unsigned_event(1, tags=[["t", "a", "b"], ["T", "c"], ["p"]])

    def match(**tags):
        return matches(parse_filter({f"#{k}": v for k, v in tags.items()}), target)

    assert match(t=["a", "z"])
    assert match(t=["a"], T=["c"])
    assert not match(t=["b"])
    assert not match(t=["c"])
    assert not match(t=[])


@pytest.mark.parametrize(
    "raw",
    [
        [],
        {"ids": "x"},
        {"ids": ["A" * 64]},
        {"kinds": [True]},
        {"since": -1},
        {"limit": 1.0},
        {"#t": [None]},
        {"#e": ["x"]},
        {"#title": ["x"]},
        {"#1": ["x"]},
        {"search": "x"},
    ],
)
def test_bad_filters(raw):
    with pytest.raises(FilterError):
        parse_filter(raw)
