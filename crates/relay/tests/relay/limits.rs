use std::io::{Read, Write};
use std::net::IpAddr;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tungstenite::Message;
use tungstenite::protocol::frame::coding::{Data, OpCode};
use tungstenite::protocol::frame::{Frame, FrameHeader};

use crate::common::{TestRelay, event_message, note, now, wait_until};

const POLICY_VIOLATION: u16 = 1008;

#[test]
fn 頻度の上限を超えた投稿と購読を断る() {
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
fn 全体と接続元ごとの接続の数に上限があり_閉じれば空く() {
    let relay = TestRelay::start(|config| {
        config.limits.max_connections = 3;
        config.limits.max_connections_per_ip = 2;
    });
    let first = relay.connect();
    let _second = relay.connect();
    assert!(relay.try_connect_with(&[]).is_err());
    drop(first);
    wait_until("閉じた接続の枠が空く", || {
        relay.try_connect_with(&[]).is_ok()
    });
}

#[test]
fn 前段が付けたヘッダーの接続元で数える() {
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
fn ping_に答える接続は残し_答えない接続は閉じる() {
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
    client.socket.send(fragment(Data::Text)).unwrap();
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(3) {
        if client.socket.send(fragment(Data::Continue)).is_err() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(matches!(
        client.wait_for_close(),
        Some(POLICY_VIOLATION) | None
    ));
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
