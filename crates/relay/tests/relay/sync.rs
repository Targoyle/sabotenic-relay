use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use sabotenic_negentropy::{Client as Negentropy, FrameLimit, Id, ItemSet, ItemSetBuilder};
use sabotenic_proto::signing::SigningKey;
use sabotenic_proto::{Event, hex};
use sabotenic_relay::config::Config;
use serde_json::{Value, json};

use crate::common::*;
use crate::metrics::{page_where, read_metrics, serve_metrics};

const MOST_ROUND_TRIPS: usize = 2_000;
const EMPTY_SET: &str = "6100000200";

fn start(adjust: impl FnOnce(&mut Config)) -> TestRelay {
    TestRelay::start(|config| {
        config.nips.nip77 = true;
        adjust(config);
    })
}

fn notes(seed: u64, count: u64, created_at: impl Fn(u64) -> u64) -> Vec<Event> {
    let start = now() - 100_000;
    (0..count)
        .map(|n| note(seed, start + created_at(n), n.to_string()))
        .collect()
}

fn publish_all<'e>(relay: &TestRelay, events: impl IntoIterator<Item = &'e Event>) {
    let mut client = relay.connect();
    for event in events {
        client.publish_accepted(event);
    }
}

pub fn set_of<'e>(events: impl IntoIterator<Item = &'e Event>) -> ItemSet {
    let mut items = ItemSetBuilder::new(usize::MAX);
    for event in events {
        items.add(event.created_at, event.id).unwrap();
    }
    items.build()
}

pub fn ids_of<'e>(events: impl IntoIterator<Item = &'e Event>) -> BTreeSet<Id> {
    events.into_iter().map(|event| event.id).collect()
}

fn open_message(id: &str, filter: &Value, message: &[u8]) -> Value {
    json!(["NEG-OPEN", id, filter, hex::encode(message)])
}

pub fn open_empty(client: &mut Client, id: &str, filter: &Value) {
    client.send(json!(["NEG-OPEN", id, filter, EMPTY_SET]));
}

pub fn expect_refusal(client: &mut Client, id: &str, prefix: &str) -> Value {
    let reply = client.recv();
    assert_eq!((&reply[0], &reply[1]), (&json!("NEG-ERR"), &json!(id)));
    let reason = reply[2].as_str().unwrap();
    assert!(reason.starts_with(prefix), "{reply}");
    reply
}

fn has_been_answered(client: &mut Client) -> bool {
    client
        .socket
        .get_ref()
        .wait_at_most(Duration::from_millis(1));
    let read = client.socket.read();
    client.socket.get_ref().wait_at_most(PATIENCE);
    !matches!(read, Err(error) if is_read_timeout(&error))
}

#[derive(Debug, Default)]
pub struct Difference {
    pub have: BTreeSet<Id>,
    pub need: BTreeSet<Id>,
    round_trips: usize,
    longest_response: usize,
}

pub fn synchronize(
    client: &mut Client,
    id: &str,
    filter: &Value,
    own: &ItemSet,
    limit: usize,
) -> Difference {
    let negentropy = Negentropy::new(own, FrameLimit::new(limit).unwrap());
    let mut found = Difference::default();
    client.send(open_message(id, filter, &negentropy.initiate()));
    loop {
        let reply = client.recv();
        assert_eq!((&reply[0], &reply[1]), (&json!("NEG-MSG"), &json!(id)));
        let response = hex::decode_either_case(reply[2].as_str().unwrap().as_bytes()).unwrap();
        found.round_trips += 1;
        found.longest_response = found.longest_response.max(response.len());
        assert!(found.round_trips < MOST_ROUND_TRIPS);
        let reconciled = negentropy.reconcile(&response).unwrap();
        found.have.extend(reconciled.have);
        found.need.extend(reconciled.need);
        let Some(message) = reconciled.next_message else {
            client.send(json!(["NEG-CLOSE", id]));
            return found;
        };
        client.send(json!(["NEG-MSG", id, hex::encode(&message)]));
    }
}

#[test]
fn 両側の差分を_応答のサイズの上限によらず正しく求める() {
    let events = notes(1, 400, |n| n / 3);
    let is_missing_here = |n: usize| n.is_multiple_of(9);
    let is_missing_there = |n: usize| n % 9 == 4 || (200..260).contains(&n);
    let part = |is_left_out: &dyn Fn(usize) -> bool| -> Vec<&Event> {
        let numbered = events.iter().enumerate();
        numbered
            .filter(|(n, _)| !is_left_out(*n))
            .map(|(_, event)| event)
            .collect()
    };
    let (here, there) = (part(&is_missing_here), part(&is_missing_there));
    let (here_ids, there_ids) = (ids_of(here.iter().copied()), ids_of(there.iter().copied()));
    let own = set_of(here);
    for max_response_bytes in [60_000, 1_000, 194] {
        let relay = start(|config| config.sync.max_response_bytes = max_response_bytes);
        publish_all(&relay, there.iter().copied());
        let mut client = relay.connect();
        for limit in [60_000, 300] {
            let found = synchronize(&mut client, "s", &json!({}), &own, limit);
            assert_eq!(found.have, &here_ids - &there_ids);
            assert_eq!(found.need, &there_ids - &here_ids);
            assert!(found.longest_response <= max_response_bytes);
            match max_response_bytes.min(limit) {
                60_000 => assert!(found.round_trips <= 5, "{}", found.round_trips),
                ..=300 => assert!(found.round_trips > 10, "{}", found.round_trips),
                _ => {}
            }
        }
    }
}

#[test]
fn 集合には_フィルターに一致するものだけが入り_削除済みと期限切れは入らない() {
    let relay = start(|_| {});
    let key = SigningKey::from_seed(1);
    let created_at = now() - 100;
    let event = |kind, tags: &[[&str; 2]], content: &str| {
        let tags = tags.iter().map(|tag| tag.map(str::to_owned).to_vec());
        key.sign_event(created_at, kind, tags.collect(), content)
    };
    let kept = event(1, &[], "残る");
    let deleted = event(1, &[], "消す");
    let expires_at = now() + 2;
    let expiring = event(1, &[["expiration", &expires_at.to_string()]], "期限付き");
    let other_kind = event(7, &[], "+");
    let other_author = note(2, created_at, "別の著者");
    let request = event(5, &[["e", &hex_id(&deleted)]], "");
    let mut client = relay.connect();
    for event in [
        &kept,
        &deleted,
        &expiring,
        &other_kind,
        &other_author,
        &request,
    ] {
        client.publish_accepted(event);
    }

    let filter = json!({"kinds": [1], "authors": [author(&kept)]});
    let nothing = set_of([]);
    let need = |client: &mut Client| synchronize(client, "s", &filter, &nothing, 60_000).need;
    assert_eq!(need(&mut client), ids_of([&kept, &expiring]));
    wait_until("期限を過ぎる", || now() > expires_at);
    assert_eq!(need(&mut client), ids_of([&kept]));
    let of_empty = synchronize(&mut client, "s", &json!({"kinds": []}), &nothing, 60_000);
    assert!(of_empty.need.is_empty());
}

#[test]
fn limit_のあるフィルターは_新しい順に_limit_件の集合になる() {
    let events = notes(1, 30, |n| n);
    let relay = start(|config| {
        config.limits.max_limit = 5;
        config.limits.default_limit = 5;
    });
    publish_all(&relay, &events);
    let mut client = relay.connect();
    let nothing = set_of([]);
    let mut need = |filter| synchronize(&mut client, "s", &filter, &nothing, 60_000).need;
    assert_eq!(need(json!({"limit": 12})), ids_of(&events[18..]));
    assert_eq!(need(json!({"limit": 0})), BTreeSet::new());
    assert_eq!(need(json!({})), ids_of(&events));
}

#[test]
fn 上限件数ちょうどまで同期でき_超えると_blocked_と最大件数を返す() {
    let events = notes(1, 21, |n| n);
    let relay = start(|config| config.sync.max_records = 20);
    publish_all(&relay, &events[..20]);
    let mut client = relay.connect();
    let nothing = set_of([]);
    let found = synchronize(&mut client, "s", &json!({}), &nothing, 60_000);
    assert_eq!(found.need, ids_of(&events[..20]));

    client.publish_accepted(&events[20]);
    open_empty(&mut client, "s", &json!({}));
    assert_eq!(
        client.recv(),
        json!(["NEG-ERR", "s", "blocked: this query is too big", 20])
    );
    client.send(json!(["NEG-MSG", "s", "61"]));
    expect_refusal(&mut client, "s", "closed: ");
    let found = synchronize(&mut client, "s", &json!({"limit": 20}), &nothing, 60_000);
    assert_eq!(found.need, ids_of(&events[1..]));
}

#[test]
fn コストの上限を超えるフィルターを_blocked_で拒否する() {
    let relay = start(|config| {
        config.storage.max_query_effort = 60;
        config.storage.query_budget = 10;
    });
    publish_all(&relay, &notes(1, 100, |n| n));
    let mut client = relay.connect();
    open_empty(&mut client, "s", &json!({}));
    expect_refusal(&mut client, "s", "blocked: ");
    open_empty(&mut client, "s", &json!({"limit": 5}));
    assert_eq!(client.recv()[0], "NEG-MSG");
}

#[test]
fn 無効なときは_unsupported_で拒否し_購読には影響しない() {
    let relay = TestRelay::start(|_| {});
    let mut client = relay.connect();
    assert!(client.query("s", json!({"kinds": [1]})).is_empty());
    open_empty(&mut client, "s", &json!({}));
    expect_refusal(&mut client, "s", "unsupported: ");
    client.send(json!(["NEG-MSG", "s", "61"]));
    expect_refusal(&mut client, "s", "unsupported: ");
    client.send(json!(["NEG-CLOSE", "s"]));
    let event = note(1, now(), "まだ届く");
    relay.connect().publish_accepted(&event);
    assert_eq!(client.recv()[2]["id"], hex_id(&event));
}

#[test]
fn req_と同じ条件で不正なフィルターと_id_と検索を拒否する() {
    let relay = start(|config| {
        config.nips.nip50 = true;
        config.limits.max_subid_length = 5;
        config.limits.max_filter_values = 3;
        config.limits.max_filter_values_per_request = 6;
        config.limits.max_filter_values_per_connection = 8;
    });
    let mut client = relay.connect();
    let authors = |count: u64| -> Vec<String> { (0..count).map(|n| format!("{n:064x}")).collect() };
    for (id, filter, prefix) in [
        ("s", json!({"search": "nostr"}), "unsupported: "),
        ("s", json!({"unknown": 1}), "unsupported: "),
        ("s", json!({"kinds": ["x"]}), "invalid: "),
        ("s", json!({"kinds": [1, 2, 3, 4]}), "invalid: "),
        (
            "s",
            json!({"authors": authors(3), "kinds": [1, 2, 3]}),
            "error: ",
        ),
        ("longer", json!({}), "invalid: "),
        ("", json!({}), "invalid: "),
    ] {
        open_empty(&mut client, id, &filter);
        expect_refusal(&mut client, id, prefix);
    }

    let three = json!({"authors": authors(3)});
    client.query("a", three.clone());
    client.query("b", three.clone());
    open_empty(&mut client, "s", &three);
    expect_refusal(&mut client, "s", "error: ");
    client.send(json!(["CLOSE", "b"]));
    for _ in 0..5 {
        open_empty(&mut client, "s", &three);
        assert_eq!(client.recv()[0], "NEG-MSG");
    }
}

#[test]
fn 壊れたメッセージは_invalid_で拒否し_未対応のバージョンには対応するバージョンを返す() {
    let relay = start(|config| config.sync.max_request_bytes = 200);
    let mut client = relay.connect();
    for message in ["zz", "616", "", "00", "6101", "61000003"] {
        client.send(json!(["NEG-OPEN", "s", {}, message]));
        expect_refusal(&mut client, "s", "invalid: ");
        client.send(json!(["NEG-MSG", "s", "61"]));
        expect_refusal(&mut client, "s", "closed: ");

        open_empty(&mut client, "s", &json!({}));
        assert_eq!(client.recv()[0], "NEG-MSG");
        client.send(json!(["NEG-MSG", "s", message]));
        expect_refusal(&mut client, "s", "invalid: ");
        client.send(json!(["NEG-MSG", "s", "61"]));
        expect_refusal(&mut client, "s", "closed: ");
    }
    client.send(json!(["NEG-OPEN", "s", {}, "61".repeat(201)]));
    expect_refusal(&mut client, "s", "invalid: ");
    client.send(json!(["NEG-OPEN", "s", {}, "62ffff"]));
    assert_eq!(client.recv(), json!(["NEG-MSG", "s", "61"]));
    client.send(json!(["NEG-MSG", "s", EMPTY_SET]));
    assert_eq!(client.recv()[0], "NEG-MSG");
}

#[test]
fn 同期の_id_は_購読の_id_と別に扱い_同じ_id_で開き直せる() {
    let events = notes(1, 10, |n| n);
    let relay = start(|config| config.sync.max_syncs_per_connection = 2);
    let mut client = relay.connect();
    client.watch_for_delivery_of(events.last().unwrap());
    publish_all(&relay, &events);
    client.wait_for_watched_delivery();
    assert_eq!(client.query("a", json!({"limit": 3})).len(), 3);
    for id in ["a", "b", "a", "a"] {
        open_empty(&mut client, id, &json!({}));
        let reply = client.recv();
        assert_eq!((&reply[0], &reply[1]), (&json!("NEG-MSG"), &json!(id)));
    }
    open_empty(&mut client, "c", &json!({}));
    expect_refusal(&mut client, "c", "error: ");
    client.send(json!(["CLOSE", "a"]));
    client.send(json!(["NEG-MSG", "a", EMPTY_SET]));
    assert_eq!(client.recv()[0], "NEG-MSG");
    client.send(json!(["NEG-CLOSE", "a"]));
    client.send(json!(["NEG-MSG", "a", EMPTY_SET]));
    expect_refusal(&mut client, "a", "closed: ");
    open_empty(&mut client, "c", &json!({}));
    assert_eq!(client.recv()[0], "NEG-MSG");
}

#[test]
fn 応答を待っていた同期は_時間切れになると_closed_で閉じる() {
    let relay = start(|config| config.sync.idle_timeout_secs = 2);
    let mut client = relay.connect();
    let opened = Instant::now();
    for id in ["quiet", "busy"] {
        open_empty(&mut client, id, &json!({}));
        assert_eq!(client.recv()[0], "NEG-MSG");
    }
    std::thread::sleep(Duration::from_millis(1_200));
    client.send(json!(["NEG-MSG", "busy", EMPTY_SET]));
    assert_eq!(client.recv()[1], "busy");
    assert_eq!(
        client.recv(),
        json!(["NEG-ERR", "quiet", "closed: you took too long to respond!"])
    );
    assert!(opened.elapsed() >= Duration::from_secs(2));
    client.send(json!(["NEG-MSG", "busy", EMPTY_SET]));
    assert_eq!(client.recv()[0], "NEG-MSG");
    client.send(json!(["NEG-MSG", "quiet", EMPTY_SET]));
    expect_refusal(&mut client, "quiet", "closed: ");
}

#[test]
fn neg_open_は_req_と同じレートで拒否し_続きのメッセージは遅らせて処理する() {
    const BURST: usize = 3;
    const PER_SEC: u32 = 20;
    let events = notes(1, 200, |n| n);
    let relay = start(|config| {
        config.sync.max_response_bytes = 300;
        config.limits.req_rate_per_sec = PER_SEC;
        config.limits.req_burst = u32::try_from(BURST).unwrap();
    });
    publish_all(&relay, &events);

    let mut client = relay.connect();
    let started = Instant::now();
    let found = synchronize(&mut client, "s", &json!({}), &set_of([]), 60_000);
    assert_eq!(found.need, ids_of(&events));
    assert!(found.round_trips > BURST * 5, "{}", found.round_trips);
    let least =
        Duration::from_secs(1) * u32::try_from(found.round_trips - BURST).unwrap() / PER_SEC;
    assert!(
        started.elapsed() >= least * 9 / 10,
        "{:?}",
        started.elapsed()
    );

    let mut client = relay.connect();
    for _ in 0..BURST * 2 {
        client.send(json!(["REQ", "r", {"limit": 0}]));
    }
    open_empty(&mut client, "s", &json!({}));
    let reply = loop {
        let reply = client.recv();
        if reply[1] == "s" {
            break reply;
        }
    };
    assert_eq!(
        reply,
        json!(["NEG-ERR", "s", "rate-limited: too many requests"])
    );
}

#[test]
fn メモリの上限を超える同期を拒否し_切断すると解放する() {
    const SYNCS: usize = 100;
    let relay = start(|config| {
        config.sync.max_records = 1_000;
        config.sync.max_memory_mib = 1;
        config.sync.max_memory_per_ip_mib = 0;
        config.sync.max_syncs_per_connection = SYNCS;
    });
    publish_all(&relay, &notes(1, 600, |n| n));
    let open_until_refused = || {
        let mut client = relay.connect();
        for opened in 0..SYNCS {
            let id = opened.to_string();
            open_empty(&mut client, &id, &json!({}));
            let reply = client.recv();
            if reply[0] == "NEG-ERR" {
                assert_eq!(
                    reply[2],
                    "error: open syncs on this relay use too much memory"
                );
                return (opened, client);
            }
        }
        panic!("上限に達するはず");
    };
    let (opened, mut client) = open_until_refused();
    assert!((30..=48).contains(&opened), "{opened}");
    client.send(json!(["NEG-CLOSE", "0"]));
    client.send(json!(["NEG-CLOSE", "1"]));
    open_empty(&mut client, "again", &json!({}));
    assert_eq!(client.recv()[0], "NEG-MSG");

    let mut other = relay.connect();
    client.socket.close(None).unwrap();
    client.wait_for_close();
    wait_until("切断した接続のメモリが戻る", || {
        open_empty(&mut other, "s", &json!({}));
        other.recv()[0] == "NEG-MSG"
    });
    drop(other);
    wait_until("すべての接続のメモリが戻る", || {
        open_until_refused().0 == opened
    });
}

#[test]
fn 多数の接続が集合を構築している間も_req_に応答する() {
    const CONNECTIONS: usize = 8;
    const SYNCS: usize = 8;
    let events = notes(1, 1_000, |n| n);
    let relay = start(|config| {
        config.storage.query_threads = 1;
        config.storage.query_budget = 2;
    });
    publish_all(&relay, &events);
    let mut others: Vec<Client> = (0..CONNECTIONS).map(|_| relay.connect()).collect();
    let mut client = relay.connect();
    for other in &mut others {
        for id in 0..SYNCS {
            open_empty(other, &id.to_string(), &json!({}));
        }
    }
    let answered = client.query("r", json!({"limit": 5}));
    assert_eq!(answered.len(), 5);
    assert!(!others.iter_mut().any(has_been_answered));
    for other in &mut others {
        let mut answered = BTreeSet::new();
        for _ in 0..SYNCS {
            let reply = other.recv();
            assert_eq!(reply[0], "NEG-MSG");
            answered.insert(reply[1].as_str().unwrap().to_owned());
        }
        assert_eq!(answered.len(), SYNCS);
    }
}

#[test]
fn 同期の開始と終了と_拒否の理由と_使用中のメモリを計測値に出す() {
    let relay = start(|config| {
        serve_metrics(config);
        config.sync.max_records = 3;
    });
    publish_all(&relay, &notes(1, 2, |n| n));
    let mut client = relay.connect();
    open_empty(&mut client, "a", &json!({}));
    assert_eq!(client.recv()[0], "NEG-MSG");
    let page = read_metrics(&relay);
    assert_eq!(page.value("sabotenic_syncs_open"), 1.0);
    assert!(page.labeled("sabotenic_memory_bytes", "syncs") > 0.0);
    client.send(json!(["NEG-CLOSE", "a"]));
    let page = page_where(&relay, "NEG-CLOSE で終わる", |page| {
        page.value("sabotenic_syncs_open") == 0.0
    });
    assert_eq!(page.value("sabotenic_syncs_finished_total"), 1.0);
    assert_eq!(page.labeled("sabotenic_memory_bytes", "syncs"), 0.0);

    open_empty(&mut client, "b", &json!({}));
    assert_eq!(client.recv()[0], "NEG-MSG");
    publish_all(&relay, &notes(2, 2, |n| n));
    open_empty(&mut client, "c", &json!({}));
    expect_refusal(&mut client, "c", "blocked: ");
    client.send(json!(["NEG-MSG", "unknown", EMPTY_SET]));
    expect_refusal(&mut client, "unknown", "closed: ");
    client.send(json!(["NEG-MSG", "b", "00"]));
    expect_refusal(&mut client, "b", "invalid: ");
    open_empty(&mut client, "d", &json!({"kinds": "x"}));
    expect_refusal(&mut client, "d", "invalid: ");
    open_empty(&mut client, "e", &json!({"search": "x"}));
    expect_refusal(&mut client, "e", "unsupported: ");
    client.send(json!(["NEG-CLOSE", "unknown"]));
    open_empty(&mut client, "f", &json!({"limit": 1}));
    assert_eq!(client.recv()[0], "NEG-MSG");

    let page = read_metrics(&relay);
    let refused = |reason| page.labeled("sabotenic_syncs_refused_total", reason);
    assert_eq!(refused("too_many_records"), 1.0);
    assert_eq!(refused("not_open"), 1.0);
    assert_eq!(refused("malformed"), 2.0);
    assert_eq!(refused("unsupported"), 1.0);
    assert_eq!(page.sum("sabotenic_syncs_refused_total"), 5.0);
    assert_eq!(page.sum("sabotenic_requests_closed_total"), 0.0);
    assert_eq!(page.value("sabotenic_syncs_opened_total"), 4.0);
    assert_eq!(page.value("sabotenic_syncs_finished_total"), 1.0);
    assert_eq!(page.value("sabotenic_syncs_open"), 1.0);
    let messages = |of| page.labeled("sabotenic_messages_received_total", of);
    assert_eq!(
        (
            messages("NEG-OPEN"),
            messages("NEG-MSG"),
            messages("NEG-CLOSE")
        ),
        (6.0, 2.0, 2.0)
    );
    drop(client);
    let page = page_where(&relay, "切断で終わる", |page| {
        page.value("sabotenic_syncs_open") == 0.0
    });
    assert_eq!(page.value("sabotenic_syncs_finished_total"), 1.0);
}
