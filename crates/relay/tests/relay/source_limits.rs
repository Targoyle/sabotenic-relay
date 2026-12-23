use std::net::IpAddr;
use std::time::{Duration, Instant};

use sabotenic_proto::signing::SigningKey;
use sabotenic_relay::config::Config;
use serde_json::{Value, json};

use crate::common::{Client, TestRelay, event_message, hex_id, note, now, wait_until};

const BURST: usize = 5;
const ROUNDS: usize = 10;

pub fn behind_proxy(config: &mut Config) {
    config.server.client_ip_header = "x-real-ip".to_owned();
    config.server.trusted_proxies = vec![IpAddr::from([127, 0, 0, 1])];
}

pub fn connect_from(relay: &TestRelay, address: &str) -> Client {
    let mut connected = None;
    wait_until("前の接続のスロットが空く", || {
        connected = relay.try_connect_with(&[("X-Real-IP", address)]).ok();
        connected.is_some()
    });
    connected.unwrap()
}

fn allowed_within(elapsed: Duration) -> usize {
    BURST + 1 + usize::try_from(elapsed.as_secs()).unwrap()
}

#[test]
fn 接続し直しても_接続元ごとの投稿の頻度は上限に収まる() {
    let relay = TestRelay::start(|config| {
        behind_proxy(config);
        config.limits.max_connections_per_ip = 1;
        config.limits.event_rate_per_sec = 1;
        config.limits.event_burst = u32::try_from(BURST).unwrap();
    });
    let base = now();
    let started = Instant::now();
    let mut accepted = 0;
    for round in 0..ROUNDS {
        let mut client = connect_from(&relay, "192.0.2.1");
        for n in 0..BURST {
            let event = note(1, base, format!("{round}-{n}"));
            accepted += usize::from(client.publish(&event).0);
        }
    }
    let allowed = allowed_within(started.elapsed());
    assert!(accepted <= allowed, "{accepted} > {allowed}");
}

#[test]
fn 接続し直しても_接続元ごとの購読の頻度は上限に収まる() {
    let relay = TestRelay::start(|config| {
        behind_proxy(config);
        config.limits.max_connections_per_ip = 1;
        config.limits.req_rate_per_sec = 1;
        config.limits.req_burst = u32::try_from(BURST).unwrap();
    });
    let started = Instant::now();
    let mut accepted = 0;
    for _ in 0..ROUNDS {
        let mut client = connect_from(&relay, "192.0.2.1");
        for _ in 0..BURST {
            client.send(json!(["REQ", "s", {"kinds": [1], "limit": 0}]));
            accepted += usize::from(client.recv()[0] == "EOSE");
        }
    }
    let allowed = allowed_within(started.elapsed());
    assert!(accepted <= allowed, "{accepted} > {allowed}");
}

#[test]
fn 接続元_1_つが投稿を続けても_ほかの接続元の投稿を保存できる() {
    const CONNECTIONS: usize = 4;
    let defaults = Config::default().limits;
    let relay = TestRelay::start(|config| {
        behind_proxy(config);
        config.limits.max_connections_per_ip = CONNECTIONS;
        config.limits.event_rate_per_sec = defaults.event_rate_per_sec;
        config.limits.event_burst = defaults.event_burst;
    });
    let base = now();
    let mut content_bytes = 120 * 1024;
    for connection in 0..CONNECTIONS {
        let mut client = connect_from(&relay, "192.0.2.1");
        for n in 0..defaults.event_burst {
            let content = format!("{connection}-{n}-{}", "x".repeat(content_bytes));
            if !client.publish(&note(1, base, content)).0 {
                content_bytes /= 2;
            }
        }
    }
    connect_from(&relay, "192.0.2.2").publish_accepted(&note(2, base, "x"));
}

#[test]
fn 接続元_1_つがタグの多い投稿を続けても_受け付ける量は限られ_ほかの接続元の投稿をすぐに保存できる()
{
    const CONNECTIONS: usize = 4;
    const EVENTS: usize = 10;
    const TAGS: usize = 2000;
    const BURST_COST: usize = 20_000;
    const COST_PER_SEC: usize = 500;
    let defaults = Config::default();
    let relay = TestRelay::start(|config| {
        behind_proxy(config);
        config.storage.map_size_mib = 128;
        config.storage.reserved_size_mib = 64;
        config.storage.write_budget = defaults.storage.write_budget;
        config.limits.event_rate_per_sec = defaults.limits.event_rate_per_sec;
        config.limits.event_burst = defaults.limits.event_burst;
    });
    let base = now();
    let key = SigningKey::from_seed(1);
    let messages: Vec<String> = (0..CONNECTIONS * EVENTS)
        .map(|n| event_message(&key.sign_event(base, 1, topics(n, TAGS), "")))
        .collect();
    let mut other = connect_from(&relay, "192.0.2.2");
    let mut senders = Vec::new();
    let started = Instant::now();
    for texts in messages.chunks(EVENTS) {
        let mut client = connect_from(&relay, "192.0.2.1");
        for text in texts {
            client.send_text(text.clone());
        }
        senders.push(client);
    }
    std::thread::sleep(Duration::from_millis(100));
    let asked = Instant::now();
    other.publish_accepted(&note(2, base, "x"));
    let waited = asked.elapsed();
    assert!(waited < Duration::from_secs(1), "{waited:?}");

    let replies: Vec<Value> = senders
        .iter_mut()
        .flat_map(|client| (0..EVENTS).map(|_| client.recv()).collect::<Vec<_>>())
        .collect();
    let secs = usize::try_from(started.elapsed().as_secs()).unwrap() + 1;
    let (accepted, refused): (Vec<_>, Vec<_>) =
        replies.into_iter().partition(|reply| reply[2] == true);
    let allowed = (BURST_COST + COST_PER_SEC * secs) / TAGS;
    assert!(
        (1..=allowed).contains(&accepted.len()),
        "{}",
        accepted.len()
    );
    for reply in refused {
        let reason = reply[3].as_str().unwrap();
        assert!(reason.starts_with("rate-limited: ") && reason.contains("short time"));
        assert!(reply[4].as_str().unwrap().parse::<u64>().unwrap() > 0);
    }
}

fn topics(n: usize, count: usize) -> Vec<Vec<String>> {
    (0..count)
        .map(|tag| vec!["t".to_owned(), format!("{n:x}-{tag:x}")])
        .collect()
}

fn follows(count: usize) -> Vec<Vec<String>> {
    (0..count)
        .map(|n| vec!["p".to_owned(), format!("{n:064x}")])
        .collect()
}

#[test]
fn 一日に保存できる量は_接続し直しても引き継ぎ_重複した投稿は数えない() {
    let relay = TestRelay::start(|config| {
        behind_proxy(config);
        config.limits.max_stored_mib_per_day_per_ip = 1;
    });
    let base = now();
    let large = |n: usize| note(1, base, format!("{n}-{}", "x".repeat(120 * 1024)));
    let mut accepted = 0;
    let mut reason = String::new();
    for n in 0..12 {
        let mut client = connect_from(&relay, "192.0.2.1");
        for _ in 0..3 {
            let (is_accepted, message) = client.publish(&large(n));
            accepted += usize::from(is_accepted && message.is_empty());
            reason = message;
        }
    }
    assert_eq!(accepted, 8);
    assert!(
        reason.starts_with("rate-limited: ") && reason.contains("last day"),
        "{reason}"
    );
    connect_from(&relay, "192.0.2.2").publish_accepted(&large(100));
}

#[test]
fn 大きなフォローリストを_続けて更新できる() {
    const FOLLOWS: usize = 1_700;
    let defaults = Config::default();
    let relay = TestRelay::start(|config| {
        config.storage.map_size_mib = 128;
        config.limits.event_rate_per_sec = defaults.limits.event_rate_per_sec;
        config.limits.event_burst = defaults.limits.event_burst;
    });
    let base = now() - 100;
    let key = SigningKey::from_seed(1);
    let mut client = relay.connect();
    for update in 0..10 {
        let list = key.sign_event(base + update, 3, follows(FOLLOWS), "");
        client.publish_accepted(&list);
    }
}

#[test]
fn 空きが少なくなると_大きい投稿と使用量の多い接続元を拒否し_普通の利用者の投稿は受け付ける() {
    let relay = TestRelay::start(behind_proxy);
    let base = now();
    let large = |n: usize| note(1, base, format!("{n}-{}", "x".repeat(120 * 1024)));
    let mut heavy = connect_from(&relay, "192.0.2.1");
    let refused = (0..1000)
        .map(|n| heavy.publish(&large(n)))
        .find(|(is_accepted, _)| !is_accepted);
    let reason = refused.unwrap().1;
    assert!(
        reason.starts_with("rate-limited: ") && reason.contains("low on storage space"),
        "{reason}"
    );
    assert!(!heavy.publish(&note(1, base, "short")).0);

    let mut other = connect_from(&relay, "192.0.2.2");
    let (is_accepted, reason) = other.publish(&large(1000));
    assert!(
        !is_accepted && reason.contains("only short events"),
        "{reason}"
    );
    let key = SigningKey::from_seed(2);
    let post = key.sign_event(base, 1, vec![], "hello");
    let deletion = vec![vec!["e".to_owned(), hex_id(&post)]];
    for event in [
        post,
        key.sign_event(base, 0, vec![], "{\"name\":\"a\"}"),
        key.sign_event(base, 3, follows(300), ""),
        key.sign_event(base + 1, 5, deletion, ""),
    ] {
        other.publish_accepted(&event);
    }
}
