use serde_json::{Value, json};

use crate::common::TestRelay;
use crate::metrics::{read_metrics, serve_metrics};
use crate::source_limits::{behind_proxy, connect_from};
use crate::sync::open_empty;

#[test]
fn 接続元_1_つでは_購読のメモリの全体の上限に届かない() {
    const CONNECTIONS: usize = 20;
    const VALUE_BYTES: usize = 120 * 1024;
    let relay = TestRelay::start(|config| {
        behind_proxy(config);
        config.limits.max_connections_per_ip = CONNECTIONS;
        config.limits.max_subscription_memory_mib = 32;
    });
    let mut open = Vec::new();
    for connection in 0..CONNECTIONS {
        let mut client = connect_from(&relay, "192.0.2.1");
        for sub in 0..20 {
            let value = format!("{connection}-{sub}-{}", "x".repeat(VALUE_BYTES));
            client.send(json!(["REQ", sub.to_string(), {"#t": [value], "limit": 0}]));
            client.recv();
        }
        open.push(client);
    }
    let mut other = connect_from(&relay, "192.0.2.2");
    other.send(json!(["REQ", "s", {"kinds": [1], "limit": 0}]));
    let reply: Value = other.recv();
    assert_eq!(reply, json!(["EOSE", "s"]));
}

#[test]
fn 接続元のメモリの上限を超える_req_と_count_は理由を付けて拒否し_購読を終えれば空く() {
    let relay = TestRelay::start(|config| {
        config.limits.max_subscription_memory_mib = 10;
        config.limits.max_subscription_memory_percent_per_ip = 4;
        serve_metrics(config);
    });
    let long_value = |name: &str| json!({"#r": [name.repeat(100_000)], "limit": 0});
    let mut first = relay.connect();
    let mut second = relay.connect();
    for id in ["a", "b", "c"] {
        first.query(id, long_value(id));
    }
    for message in [
        json!(["REQ", "d", long_value("d")]),
        json!(["COUNT", "d", {"#r": ["d".repeat(120_000), "e".repeat(5_000)]}]),
    ] {
        second.send(message);
        let closed = second.recv();
        assert_eq!((&closed[0], &closed[1]), (&json!("CLOSED"), &json!("d")));
        let reason = closed[2].as_str().unwrap();
        assert!(
            reason.starts_with("error: ") && reason.contains("your address need too much memory"),
            "{reason}"
        );
    }
    let page = read_metrics(&relay);
    let closed = |reason| page.labeled("sabotenic_requests_closed_total", reason);
    assert_eq!(closed("source_memory_full"), 2.0);
    assert_eq!(page.sum("sabotenic_requests_closed_total"), 2.0);
    second.query(
        "short",
        json!({"#r": ["https://relay.example/"], "limit": 0}),
    );
    first.send(json!(["CLOSE", "a"]));
    first.query("b", json!({"kinds": [1], "limit": 0}));
    second.query("d", long_value("d"));
}

#[test]
fn 接続元の値の数の上限を超えた要求は_メモリの上限とは別の理由で計測値に数える() {
    const VALUES: usize = 2_000;
    let relay = TestRelay::start(|config| {
        config.nips.nip77 = true;
        config.limits.max_filter_values_per_request = VALUES;
        config.limits.max_filter_values_per_connection = VALUES;
        config.limits.max_filter_values_per_ip = VALUES;
        serve_metrics(config);
    });
    let mut first = relay.connect();
    let mut second = relay.connect();
    first.query("a", json!({"kinds": [1, 2], "limit": 0}));
    let kinds: Vec<usize> = (1..VALUES).collect();
    second.send(json!(["REQ", "b", {"kinds": kinds, "limit": 0}]));
    assert_eq!(second.recv()[0], "CLOSED");
    open_empty(&mut second, "c", &json!({"kinds": kinds}));
    assert_eq!(second.recv()[0], "NEG-ERR");
    let page = read_metrics(&relay);
    for name in [
        "sabotenic_requests_closed_total",
        "sabotenic_syncs_refused_total",
    ] {
        assert_eq!(page.labeled(name, "source_too_heavy"), 1.0, "{name}");
        assert_eq!(page.sum(name), 1.0, "{name}");
    }
}

#[test]
fn 既定の上限で_フォロー_3000_人のタイムラインを_32_本の接続で開ける() {
    const FOLLOWS: usize = 3000;
    const AUTHORS_PER_REQUEST: usize = 1500;
    let relay = TestRelay::start(|_| {});
    let follows: Vec<String> = (0..FOLLOWS).map(|n| format!("{n:064x}")).collect();
    let timeline: Vec<Value> = follows
        .chunks(AUTHORS_PER_REQUEST)
        .map(|authors| json!({"authors": authors, "limit": 0}))
        .collect();
    let mut open = Vec::new();
    for _ in 0..32 {
        let mut client = relay.connect();
        for (part, filter) in timeline.iter().enumerate() {
            assert!(client.query(&part.to_string(), filter.clone()).is_empty());
        }
        open.push(client);
    }
}

#[test]
fn 同期のメモリは_購読のメモリの上限に数えない() {
    const SYNCS: usize = 5;
    let relay = TestRelay::start(|config| {
        config.nips.nip77 = true;
        config.limits.max_subscription_memory_mib = 1;
        config.limits.max_subscription_memory_percent_per_ip = 1;
    });
    let mut client = relay.connect();
    for sync in 0..SYNCS {
        let id = sync.to_string();
        open_empty(&mut client, &id, &json!({"#r": ["x".repeat(5_000)]}));
        assert_eq!(client.recv()[0], "NEG-MSG");
    }
    assert!(client.query("s", json!({"kinds": [1]})).is_empty());
}
