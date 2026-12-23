import asyncio
import json
import tomllib
from random import Random

import pytest

from ..nostr.event import Key, compute_id, verify_signature_over_id
from ..soak.authors import Author, broken_event, mixed_batch
from ..soak.clients import Admin
from ..soak.hostile import masked, mutated
from ..soak.ledger import Ledger, Plan
from ..soak.mixed import OPEN_COUNTS, left_over
from ..soak.relay_process import (
    SERVING_METRICS,
    STARTED,
    RelayFailed,
    count_warnings,
    parse_database_figures,
    parse_metrics,
    parse_process_memory,
    problem_lines,
)
from ..soak.settings import (
    MIB,
    crash_tables,
    example_tables,
    memory_limit,
    mixed_load_tables,
    parse_changes,
    to_toml,
    with_changes,
)

ADMIN = Key.from_label("soak test administrator").pubkey
LOG = """\
2026-01-01T00:00:00Z  INFO sabotenic_relay: started listening address=127.0.0.1:41234 workers=3
2026-01-01T00:00:00Z  INFO sabotenic_relay::relay: serving metrics listen=127.0.0.1:41235
2026-01-01T00:00:01Z  WARN sabotenic_relay::worker: memory waiting to be sent exceeds the limit used=5
2026-01-01T00:00:02Z  WARN sabotenic_relay::worker: memory waiting to be sent exceeds the limit used=6
"""


def plan(name: str, *removes: str, **options) -> Plan:
    return Plan({"id": name, "kind": 1}, removes=removes, **options)


def accept(ledger: Ledger, *plans: Plan) -> None:
    for accepted in plans:
        ledger.sending(accepted)
        ledger.accepted(accepted)


@pytest.fixture
def tables(tmp_path):
    return mixed_load_tables(example_tables(), tmp_path, ADMIN)


def test_configuration_enables_every_nip_and_survives_toml(tables):
    assert all(tables["nips"].values())
    assert tomllib.loads(to_toml(tables)) == tables


def test_crash_configuration_does_not_limit_the_rate(tmp_path):
    limits = crash_tables(example_tables(), tmp_path, ADMIN)["limits"]
    assert limits["event_rate_per_sec"] == limits["write_cost_per_sec_per_ip"] == 0


def test_unknown_setting_is_reported():
    with pytest.raises(ValueError, match="limits.no_such_setting"):
        with_changes(example_tables(), {"limits": {"no_such_setting": 1}})


def test_memory_limit_follows_the_configuration(tables):
    before = memory_limit(tables)
    assert before < 400 * MIB
    more_memory = with_changes(tables, {"limits": {"max_subscription_memory_mib": 9}})
    assert memory_limit(more_memory) == before + 3 * MIB
    without_search = with_changes(tables, {"nips": {"nip50": False}})
    assert memory_limit(without_search) == before - 4 * tables["search"]["memory_mib"] * MIB


def test_accepted_events_are_kept_until_their_removal_is_accepted():
    ledger = Ledger()
    accept(ledger, plan("a"), plan("b"), plan("c", is_stored=False))
    assert ledger.kept.keys() == {"a", "b"}
    removal = plan("d", "a")
    ledger.sending(removal)
    assert ledger.compare({"b"}, now=0).lost == []
    assert ledger.compare({"a", "b"}, now=0).revived == []
    ledger.accepted(removal)
    assert ledger.compare({"b"}, now=0).lost == ["d"]
    assert ledger.compare({"a", "b", "d"}, now=0).revived == ["a"]


def test_refused_removal_keeps_its_targets():
    ledger = Ledger()
    accept(ledger, plan("a"))
    removal = plan("b", "a")
    ledger.sending(removal)
    ledger.refused(removal)
    assert ledger.compare(set(), now=0).lost == ["a"]


def test_events_of_a_banned_author_are_gone_only_after_the_answer():
    class SilentAdmin(Admin):
        async def call(self, method, *params):
            assert (method, params[0]) == ("banpubkey", "banned")
            assert not ledger.kept.keys() & {"1"}
            assert not ledger.gone

    ledger = Ledger()
    for id_, pubkey in (("1", "banned"), ("2", "other")):
        accept(ledger, Plan({"id": id_, "pubkey": pubkey}))
    admin = SilentAdmin("ws://relay.example", Key.from_label("admin"), "192.0.2.1")
    assert asyncio.run(admin.ban_author("banned", ledger)) == ("1",)
    assert ledger.kept.keys() == {"2"}
    assert ledger.compare(["1", "2"], now=0).revived == ["1"]


def test_expiring_event_may_be_missing_and_must_be_gone_after_its_time():
    ledger = Ledger()
    accept(ledger, plan("a", expires_at=100))
    assert ledger.compare(set(), now=99).lost == []
    assert ledger.compare({"a"}, now=99).revived == []
    assert ledger.compare({"a"}, now=100).revived == ["a"]


def test_only_events_removed_before_a_moment_count_as_revived():
    ledger = Ledger()
    accept(ledger, plan("a"), plan("b"), plan("c", "a"))
    moment = len(ledger.gone)
    accept(ledger, plan("d", "b"))
    assert ledger.gone_before(moment, ["a", "b", "d"]) == ["a"]


def test_batches_contain_valid_events_with_enough_work():
    ledger = Ledger()
    author = Author(Key.from_label("soak test"), Random(1), ledger)
    for _ in range(3):
        batch = mixed_batch(author, [ADMIN], 10)
        accept(ledger, *batch)
        for planned in batch:
            event = planned.event
            assert compute_id(event) == event["id"]
            assert int(event["id"][0], 16) < 8
            assert verify_signature_over_id(event)
            assert len(json.dumps(event, ensure_ascii=False).encode()) < 64 * 1024
    broken = broken_event(author)
    assert compute_id(broken) != broken["id"]


def test_every_version_that_may_be_stored_is_removed_by_a_replacement():
    ledger = Ledger()
    author = Author(Key.from_label("soak test"), Random(1), ledger)
    first, second = author.replacement(0), author.replacement(0)
    accept(ledger, first)
    ledger.sending(second)
    ledger.refused(second)
    third = author.replacement(0)
    assert set(third.removes) == {first.id, second.id}
    accept(ledger, third)
    assert author.replacement(0).removes == (third.id,)
    assert third.event["created_at"] > first.event["created_at"]


def test_log_is_read():
    assert STARTED.search(LOG).group(1) == "127.0.0.1:41234"
    assert SERVING_METRICS.search(LOG).group(1) == "127.0.0.1:41235"
    assert count_warnings(LOG) == {"memory waiting to be sent exceeds the limit": 2}
    assert problem_lines(LOG) == []
    broken = "2026-01-01T00:00:00Z ERROR sabotenic_relay::writer: cannot store events"
    panic = "thread 'writer' panicked at crates/relay/src/writer.rs:1:1:"
    assert problem_lines(f"{LOG}{broken}\n{panic}\n") == [broken, panic]


def test_figures_are_read():
    metrics = parse_metrics(
        "# HELP sabotenic_connections_open x\nsabotenic_connections_open 3\n"
        'sabotenic_memory_bytes{use="send"} 12\n'
    )
    assert metrics == {"connections_open": 3, 'memory_bytes{use="send"}': 12}
    memory = parse_process_memory("VmHWM:\t    20 kB\nVmRSS:\t    10 kB\nThreads:\t4\n")
    assert memory == {"VmHWM": 20 * 1024, "VmRSS": 10 * 1024}
    assert parse_database_figures("events: 4\nevents waiting for removal: 2\n") == {
        "events": 4,
        "events waiting for removal": 2,
    }


def test_only_the_empty_subscription_index_may_remain():
    subscriptions = 'memory_bytes{use="subscriptions_and_queries"}'
    sending = 'memory_bytes{use="send"}'
    idle = {**dict.fromkeys(OPEN_COUNTS, 0), "connections_accepted_total": 9, subscriptions: 100}
    assert left_over(idle, allowed_subscription_bytes=100) == {}
    assert left_over(idle, allowed_subscription_bytes=99) == {subscriptions: 100}
    busy = {**idle, "connections_open": 1, sending: 1}
    assert left_over(busy, allowed_subscription_bytes=100) == {"connections_open": 1, sending: 1}


def test_changes_are_read_from_toml():
    changes = parse_changes(["search.memory_mib = 16", 'search.path = "x"', "nips.nip50 = false"])
    assert changes == {"search": {"memory_mib": 16, "path": "x"}, "nips": {"nip50": False}}
    with pytest.raises(TypeError, match=r"search\.memory_mib"):
        parse_changes(["memory_mib = 16"])


def test_a_gauge_missing_from_the_metrics_is_a_failure():
    with pytest.raises(RelayFailed, match="syncs_open"):
        left_over({}, allowed_subscription_bytes=100)


def test_masking_is_reversible():
    data = masked("サボテン".encode())
    key, payload = data[:4], data[4:]
    assert bytes(b ^ key[i % 4] for i, b in enumerate(payload)) == "サボテン".encode()


def test_mutated_messages_are_text_that_can_be_sent():
    rng = Random(1)
    valid = ["REQ", "購読", {"kinds": [1]}]
    texts = {mutated(rng, valid) for _ in range(200)}
    assert len(texts) > 100
    assert all(text.encode() is not None for text in texts)
