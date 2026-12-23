use std::io::{Read, Write};
use std::net::IpAddr;
use std::time::{Duration, Instant};

use sabotenic_proto::signing::SigningKey;
use serde_json::{Value, json};
use tungstenite::Message;
use tungstenite::protocol::frame::coding::{Data, OpCode};
use tungstenite::protocol::frame::{Frame, FrameHeader};

use crate::common::{
    Client, PATIENCE, TestRelay, author, event_message, hex_id, is_read_timeout, note, now,
    wait_until,
};
use crate::source_limits::{behind_proxy, connect_from};

const POLICY_VIOLATION: u16 = 1008;

#[test]
fn レート制限を超過した投稿と購読を拒否する() {
    let relay = TestRelay::start(|config| {
        config.limits.event_rate_per_sec = 1;
        config.limits.event_burst = 2;
        config.limits.req_rate_per_sec = 1;
        config.limits.req_burst = 1;
    });
    let mut client = relay.connect();
    let base = now();
    let results: Vec<_> = (0..3)
        .map(|i| client.publish(&note(1, base - i, "n")))
        .collect();
    assert!(results[0].0 && results[1].0 && !results[2].0);
    assert!(results[2].1.starts_with("rate-limited: "), "{results:?}");

    client.send_text(event_message(&note(1, base - 3, "n")));
    assert_is_wait_in_millis(&client.recv()[4]);

    client.query("s", json!({"kinds": [1], "limit": 0}));
    client.send(json!(["REQ", "s", {"kinds": [1]}]));
    let closed = client.recv();
    assert_eq!((&closed[0], &closed[1]), (&json!("CLOSED"), &json!("s")));
    assert!(closed[2].as_str().unwrap().starts_with("rate-limited: "));
    assert_is_wait_in_millis(&closed[3]);
    relay.connect().publish_accepted(&note(2, now(), "x"));
    client.expect_silence();
}

fn assert_is_wait_in_millis(param: &Value) {
    let wait: u64 = param.as_str().unwrap().parse().unwrap();
    assert!((1..=1000).contains(&wait), "{param}");
}

#[test]
fn 購読の数とフィルターの値の総数に上限がある() {
    let relay = TestRelay::start(|config| {
        config.limits.max_subscriptions = 3;
        config.limits.max_filter_values = 5;
        config.limits.max_filter_values_per_request = 6;
        config.limits.max_filter_values_per_connection = 10;
    });
    let mut client = relay.connect();
    let values = |count: u16| json!({"kinds": (0..count).collect::<Vec<_>>(), "limit": 0});
    client.query("a", values(5));
    client.query("b", values(4));
    client.send(json!(["REQ", "c", values(2)]));
    assert_eq!(client.recv()[0], "CLOSED");
    client.send(json!(["COUNT", "c", values(2)]));
    assert_eq!(client.recv()[0], "CLOSED");
    client.send(json!(["REQ", "c", values(4), values(3)]));
    assert_eq!(client.recv()[0], "CLOSED");
    client.query("a", values(5));
    client.query("c", values(1));
    client.send(json!(["REQ", "d", {"limit": 0}]));
    assert_eq!(client.recv()[0], "CLOSED");

    client.send(json!(["CLOSE", "a"]));
    for _ in 0..5 {
        client.send(json!(["COUNT", "n", values(5)]));
        assert_eq!(client.recv()[0], "COUNT");
    }
    client.query("d", values(5));
}

#[test]
fn フィルターの値の総数は_接続元ごとにも上限があり_接続が切れれば必ず戻る() {
    let relay = TestRelay::start(|config| {
        config.server.client_ip_header = "x-real-ip".to_owned();
        config.server.trusted_proxies = vec![IpAddr::from([127, 0, 0, 1])];
        config.limits.max_filter_values = 10;
        config.limits.max_filter_values_per_request = 10;
        config.limits.max_filter_values_per_connection = 10;
        config.limits.max_filter_values_per_ip = 25;
    });
    let connect = |address: &str| {
        relay
            .try_connect_with(&[("X-Real-IP", address)])
            .unwrap_or_else(|status| panic!("接続できない（{status}）"))
    };
    let values = |count: u16| json!({"kinds": (0..count).collect::<Vec<_>>(), "limit": 0});
    let mut staying = connect("192.0.2.1");
    staying.query("a", values(5));
    for round in 0..10 {
        let mut leaving: Vec<_> = (0..2).map(|_| connect("192.0.2.1")).collect();
        for client in &mut leaving {
            wait_until("前の回の分が戻る", || {
                client.send(json!(["REQ", "s", values(10)]));
                client.recv()[0] == "EOSE"
            });
        }
        for message in [
            json!(["REQ", "b", values(1)]),
            json!(["COUNT", "b", values(1)]),
        ] {
            staying.send(message);
            let closed = staying.recv();
            assert_eq!((&closed[0], &closed[1]), (&json!("CLOSED"), &json!("b")));
            let reason = closed[2].as_str().unwrap();
            assert!(
                reason.starts_with("error: ") && reason.contains("at most 25"),
                "{round}: {reason}"
            );
        }
        connect("192.0.2.2").query("s", values(10));
        let mut fewer = leaving.pop().unwrap();
        fewer.query("s", values(9));
        staying.query("b", values(1));
        staying.send(json!(["CLOSE", "b"]));
    }
}

fn author_kind_pairs(authors: usize, kinds: u16) -> Value {
    let authors: Vec<String> = (0..authors).map(|i| format!("{i:064x}")).collect();
    json!({"authors": authors, "kinds": (0..kinds).collect::<Vec<_>>()})
}

#[test]
fn 値数が少なくても著者と_kind_の組み合わせが多すぎる要求は拒否する() {
    let relay = TestRelay::start(|config| {
        config.limits.max_filter_values_per_request = 4000;
    });
    let mut client = relay.connect();
    for kind in ["REQ", "COUNT"] {
        client.send(json!([kind, "s", author_kind_pairs(64, 64)]));
        let closed = client.recv();
        assert_eq!(closed[0], "CLOSED");
        let reason = closed[2].as_str().unwrap();
        assert!(
            reason.starts_with("error: ") && reason.contains("4000"),
            "{reason}"
        );
    }
    assert!(client.query("s", author_kind_pairs(60, 60)).is_empty());
}

#[test]
fn 著者が多く_kind_が少ないフィルターを_10_個並べた購読は_既定の上限で開ける() {
    let relay = TestRelay::start(|_| {});
    let mut client = relay.connect();
    let mut request = vec![json!("REQ"), json!("s")];
    request.extend((0..10).map(|_| author_kind_pairs(150, 5)));
    for id in ["a", "b", "c", "d"] {
        request[1] = json!(id);
        client.send(Value::from(request.clone()));
        assert_eq!(client.recv(), json!(["EOSE", id, ["finish"]]));
    }
}

#[test]
fn ほとんど一致しないクエリはコスト上限で打ち切り_通常のクエリは最後まで応答する() {
    const EVENTS: u64 = 600;
    let relay = TestRelay::start(|config| {
        config.storage.query_budget = 100;
        config.storage.max_query_effort = 1000;
        config.limits.default_limit = 50;
    });
    let mut publisher = relay.connect();
    let base = now() - EVENTS;
    let events: Vec<_> = (0..EVENTS).map(|i| note(1, base + i, "x")).collect();
    let mut client = relay.connect();
    client.watch_for_delivery_of(events.last().unwrap());
    for event in &events {
        publisher.send_text(event_message(event));
    }
    for _ in &events {
        assert_eq!(publisher.recv()[2], true);
    }
    client.wait_for_watched_delivery();

    let everyone = json!({"authors": [author(&events[0])]});
    let hopeless = json!({"authors": [author(&events[0])], "#t": ["none"]});
    assert_eq!(client.query("fine", everyone.clone()).len(), 50);
    client.send(json!(["COUNT", "fine", {"ids": [hex_id(&events[0])]}]));
    assert_eq!(client.recv(), json!(["COUNT", "fine", {"count": 1}]));

    client.send(json!(["COUNT", "heavy", hopeless]));
    assert_ended_for_effort(&client.recv(), "heavy");
    client.send(json!(["REQ", "heavy", everyone, hopeless]));
    for _ in 0..50 {
        assert_eq!(client.recv()[0], "EVENT");
    }
    assert_ended_for_effort(&client.recv(), "heavy");
    client.send(json!(["CLOSE", "fine"]));
    client.query("other", json!({"ids": [hex_id(&events[0])]}));
    publisher.publish_accepted(&note(1, now(), "もう届かない"));
    client.expect_silence();
}

fn assert_ended_for_effort(closed: &Value, id: &str) {
    assert_eq!((&closed[0], &closed[1]), (&json!("CLOSED"), &json!(id)));
    let reason = closed[2].as_str().unwrap();
    assert!(
        reason.starts_with("error: ") && reason.contains("too much work"),
        "{reason}"
    );
}

#[test]
fn 購読の索引のメモリに上限があり_購読を終えれば空く() {
    let relay = TestRelay::start(|config| {
        config.server.workers = 1;
        config.limits.max_subscription_memory_mib = 1;
        config.limits.max_subscription_memory_percent_per_ip = 0;
        config.limits.max_filter_values_per_connection = 100_000;
    });
    let mut client = relay.connect();
    let authors = |sub: usize| {
        let authors: Vec<String> = (0..1500)
            .map(|i| format!("{:064x}", sub * 10_000 + i))
            .collect();
        json!({"authors": authors, "limit": 0})
    };
    let opened = (0..20)
        .take_while(|sub| {
            client.send(json!(["REQ", sub.to_string(), authors(*sub)]));
            let reply = client.recv();
            let is_open = reply[0] == "EOSE";
            assert!(is_open || reply[2].as_str().unwrap().starts_with("error: "));
            is_open
        })
        .count();
    assert!((1..20).contains(&opened), "{opened}");
    client.send(json!(["COUNT", "c", {"kinds": [1]}]));
    assert_eq!(client.recv()[0], "CLOSED");
    for sub in 0..opened {
        client.send(json!(["CLOSE", sub.to_string()]));
    }
    client.send(json!(["COUNT", "c", {"kinds": [1]}]));
    assert_eq!(client.recv()[0], "COUNT");
    client.query("again", authors(0));
}

#[test]
fn 容量不足時は保存を拒否し_削除依頼は受理し_クリーンアップ後に再保存できる() {
    let relay = TestRelay::start(|config| {
        behind_proxy(config);
        config.storage.map_size_mib = 4;
        config.storage.write_budget = 32;
    });
    let key = SigningKey::from_seed(1);
    let mut client = connect_from(&relay, "192.0.2.1");
    let base = now() - 1000;
    let mut stored = Vec::new();
    loop {
        let event = note(1, base + stored.len() as u64, "x".repeat(50_000));
        match client.publish(&event) {
            (true, _) => stored.push(event),
            (false, _) => break,
        }
        assert!(stored.len() < 200);
    }
    assert!(stored.len() > 10, "{}", stored.len());
    let refusal = (1..=255)
        .flat_map(|source| {
            let mut other = connect_from(&relay, &format!("198.51.100.{source}"));
            (0..1000)
                .map(move |n| other.publish(&note(2, base, format!("{source}-{n}-{:1000}", ""))))
                .find(|(is_accepted, _)| !is_accepted)
        })
        .map(|(_, reason)| reason)
        .find(|reason| !reason.starts_with("rate-limited: "))
        .unwrap();
    assert!(refusal.starts_with("error: "), "{refusal}");

    for deleted in stored.chunks(10) {
        let targets = deleted
            .iter()
            .map(|event| vec!["e".to_owned(), hex_id(event)])
            .collect();
        client.publish_accepted(&key.sign_event(now(), 5, targets, ""));
    }
    let authors = [author(&stored[0])];
    assert!(
        client
            .query("s", json!({"kinds": [1], "authors": authors}))
            .is_empty()
    );
    let mut attempt = 0;
    wait_until(
        "クリーンアップされた分だけ保存できる",
        || {
            attempt += 1;
            let event = note(1, base - attempt, "y".repeat(50_000));
            client.publish(&event).0
        },
    );
}

#[test]
fn 全体の接続数に上限があり_超過時は_503_で拒否し_切断後に空く() {
    let relay = TestRelay::start(|config| {
        config.limits.max_connections = 2;
        config.limits.max_connections_per_ip = 0;
    });
    let first = relay.connect();
    let _second = relay.connect();
    assert_refused_until_closed(&relay, first, 503);
}

#[test]
fn 接続元ごとの接続数に上限があり_超過時は_429_で拒否し_切断後に空く() {
    let relay = TestRelay::start(|config| {
        config.limits.max_connections = 100;
        config.limits.max_connections_per_ip = 2;
    });
    let first = relay.connect();
    let _second = relay.connect();
    assert_refused_until_closed(&relay, first, 429);
}

fn assert_refused_until_closed(relay: &TestRelay, open: Client, status: u16) {
    for _ in 0..10 {
        assert_eq!(relay.try_connect_with(&[]).err(), Some(status));
    }
    let response = relay.http("GET / HTTP/1.1\r\nHost: relay.example\r\n\r\n");
    assert!(
        response.starts_with(&format!("HTTP/1.1 {status} ")),
        "{response}"
    );
    for name in ["Origin", "Headers", "Methods"] {
        let header = format!("\r\nAccess-Control-Allow-{name}: ");
        assert!(response.contains(&header), "{response}");
    }
    drop(open);
    wait_until("閉じた接続のスロットが空く", || {
        relay.try_connect_with(&[]).is_ok()
    });
}

#[test]
fn リバースプロキシが付与したヘッダーの接続元で集計する() {
    let relay = TestRelay::start(|config| {
        config.server.client_ip_header = "x-real-ip".to_owned();
        config.server.trusted_proxies = vec![IpAddr::from([127, 0, 0, 1])];
        config.limits.max_connections_per_ip = 1;
    });
    let connect = |address: &str| relay.try_connect_with(&[("X-Real-IP", address)]);
    let _first = connect("2001:db8:0:1::1").unwrap();
    assert_eq!(connect("2001:db8:0:1::2").err(), Some(429));
    let _other = connect("2001:db8:0:2::1").unwrap();
    assert_eq!(relay.try_connect_with(&[]).err(), Some(400));
    let twice = [("X-Real-IP", "192.0.2.1"), ("X-Real-IP", "192.0.2.2")];
    assert_eq!(relay.try_connect_with(&twice).err(), Some(400));
}

#[test]
fn アップグレードを済ませない接続を時間で切る() {
    let relay = TestRelay::start(|config| config.limits.handshake_timeout_secs = 1);
    let mut silent = relay.dial();
    let mut halfway = relay.dial();
    halfway.write_all(b"GET / HTTP/1.1\r\nHost: x\r\n").unwrap();
    let started = Instant::now();
    let mut nothing = Vec::new();
    let _ = silent.read_to_end(&mut nothing);
    let _ = halfway.read_to_end(&mut nothing);
    assert!(nothing.is_empty());
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(10), "{elapsed:?}");
}

#[test]
fn ping_に応答する接続は維持し_応答しない接続は閉じる() {
    let relay = TestRelay::start(|config| {
        config.limits.ping_interval_secs = 1;
        config.limits.idle_timeout_secs = 3;
    });
    let mut silent = relay.connect();
    let mut lively = relay.connect();
    let until = Instant::now() + Duration::from_secs(5);
    let mut pings = 0;
    while Instant::now() < until {
        match lively.socket.read().unwrap() {
            Message::Ping(_) => pings += 1,
            other => panic!("ping のはず: {other:?}"),
        }
    }
    assert!(pings >= 3, "{pings}");
    lively.publish_accepted(&note(1, now(), "まだ使える"));
    let mut frames = Vec::new();
    silent.socket.get_mut().read_to_end(&mut frames).unwrap();
    let [high, low] = POLICY_VIOLATION.to_be_bytes();
    assert!(
        frames
            .windows(4)
            .any(|part| matches!(part, [0x88, _, a, b] if (*a, *b) == (high, low))),
        "{frames:02x?}"
    );
}

#[test]
fn 完成しないメッセージを送り続ける接続を時間で切る() {
    let relay = TestRelay::start(|config| config.limits.message_timeout_secs = 1);
    let mut client = relay.connect();
    let fragment = |opcode: Data| {
        let header = FrameHeader {
            is_final: false,
            opcode: OpCode::Data(opcode),
            ..FrameHeader::default()
        };
        Message::Frame(Frame::from_payload(header, "x".into()))
    };
    let between_fragments = Some(Duration::from_millis(100));
    let stream = client.socket.get_ref();
    stream.set_read_timeout(between_fragments).unwrap();
    let started = Instant::now();
    client.socket.send(fragment(Data::Text)).unwrap();
    let code = loop {
        assert!(started.elapsed() < PATIENCE, "時間内に閉じない");
        match client.socket.read() {
            Ok(Message::Close(frame)) => break frame.map(|frame| u16::from(frame.code)),
            Err(error) if is_read_timeout(&error) => {
                client.socket.send(fragment(Data::Continue)).unwrap();
            }
            other => panic!("close のはず: {other:?}"),
        }
    };
    assert_eq!(code, Some(POLICY_VIOLATION));
    assert!(started.elapsed() >= Duration::from_secs(1));
    relay.connect().publish_accepted(&note(1, now(), "x"));
}

#[test]
fn 大きすぎるメッセージと壊れたフレームには_符号を付けて閉じる() {
    let relay = TestRelay::start(|_| {});
    let mut oversized = relay.connect();
    let too_long = "x".repeat(128 * 1024 + 1);
    oversized.send_text(too_long);
    assert_eq!(oversized.wait_for_close(), Some(1009));

    let mut unmasked = relay.connect();
    unmasked.socket.get_mut().write_all(b"\x81\x01x").unwrap();
    assert_eq!(unmasked.wait_for_close(), Some(1002));
}
