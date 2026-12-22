use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use sabotenic_relay::{Relay, StartError};
use serde_json::{Value, json};
use tungstenite::Message;

use crate::common::{TestRelay, event_message, hex_id, note, now, small_config, temporary_dir};

#[test]
fn 終了の合図のあと_受け取った分を書き終えて_ok_を返してから閉じる() {
    let mut relay = TestRelay::start(|_| {});
    let mut clients: Vec<_> = (0..4).map(|_| relay.connect()).collect();
    let events: Vec<Vec<_>> = (0..4)
        .map(|seed| (0..50).map(|i| note(seed, now(), format!("{i}"))).collect())
        .collect();
    for (client, events) in clients.iter_mut().zip(&events) {
        for event in events {
            client.send_text(event_message(event));
        }
    }
    let stopping = std::thread::spawn(move || {
        let started = Instant::now();
        relay.stop();
        (relay, started.elapsed())
    });
    let mut acknowledged = Vec::new();
    for client in &mut clients {
        let code = loop {
            match client.socket.read() {
                Ok(Message::Text(text)) => {
                    let ok: Value = serde_json::from_str(&text).unwrap();
                    assert_eq!((&ok[0], &ok[2]), (&json!("OK"), &json!(true)));
                    acknowledged.push(ok[1].as_str().unwrap().to_owned());
                }
                Ok(Message::Close(frame)) => break frame.map(|frame| u16::from(frame.code)),
                Ok(_) => {}
                Err(error) => panic!("close のフレームが届くはず: {error}"),
            }
        };
        assert_eq!(code, Some(1001));
    }
    drop(clients);
    let (mut relay, elapsed) = stopping.join().unwrap();
    assert!(elapsed < Duration::from_secs(4), "{elapsed:?}");
    relay.restart();
    let mut client = relay.connect();
    client.send(json!(["COUNT", "c", {"ids": acknowledged}]));
    assert_eq!(
        client.recv(),
        json!(["COUNT", "c", {"count": acknowledged.len()}])
    );
}

#[test]
fn 使われているアドレスでは起動しない() {
    let relay = TestRelay::start(|_| {});
    let dir = temporary_dir();
    let mut config = small_config(dir.path());
    config.server.listen = relay.address();
    let error = Relay::start(config).unwrap_err();
    assert!(matches!(error, StartError::Listen { .. }), "{error}");
}

#[test]
fn 捨てるだけでもスレッドが止まる() {
    let relay = TestRelay::start(|_| {});
    let address = relay.address();
    let _client = relay.connect();
    drop(relay);
    assert!(TcpStream::connect(address).is_err());
}

#[test]
fn 直下のパスで情報と_websocket_の両方を受け_ほかのパスは断る() {
    let relay = TestRelay::start(|config| config.info.description = "検査用".to_owned());
    let request = |line: &str, accept: &str| {
        relay.http(&format!(
            "{line} HTTP/1.1\r\nHost: relay.example\r\nAccept: {accept}\r\n\r\n"
        ))
    };
    let document = request("GET /", "application/nostr+json");
    let (head, body) = document.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with("HTTP/1.1 200 "), "{head}");
    let information: Value = serde_json::from_str(body).unwrap();
    assert_eq!(information["description"], "検査用");
    assert!(request("GET /other", "application/nostr+json").starts_with("HTTP/1.1 404 "));
    assert!(request("GET /", "text/html").starts_with("HTTP/1.1 426 "));
    relay.connect().query("s", json!({"limit": 0}));
}

#[test]
fn 一バイトずつ届くハンドシェイクと_続けて届いたフレームを読む() {
    let relay = TestRelay::start(|_| {});
    let mut stream = relay.dial();
    stream.set_nodelay(true).unwrap();
    let head = "GET / HTTP/1.1\r\nHost: relay.example\r\nUpgrade: websocket\r\n\
        Connection: Upgrade\r\nSec-WebSocket-Version: 13\r\n\
        Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n";
    let (slowly, rest) = head.split_at(60);
    for byte in slowly.as_bytes() {
        stream.write_all(&[*byte]).unwrap();
    }
    let mut last = rest.as_bytes().to_vec();
    let text = br#"["CLOSE",1]"#;
    last.extend([0x81, 0x80 | text.len() as u8, 0, 0, 0, 0]);
    last.extend(text);
    stream.write_all(&last).unwrap();

    let mut received = Vec::new();
    while !received.windows(8).any(|part| part == b"[\"NOTICE") {
        let mut chunk = [0; 512];
        let len = stream.read(&mut chunk).unwrap();
        assert!(len > 0, "{}", String::from_utf8_lossy(&received));
        received.extend_from_slice(&chunk[..len]);
    }
    assert!(received.starts_with(b"HTTP/1.1 101 "));
}

#[test]
fn 一本の接続で開いた購読は_切れたあとに残らない() {
    let relay = TestRelay::start(|_| {});
    for _ in 0..50 {
        let mut client = relay.connect();
        client.query("s", json!({"kinds": [1]}));
    }
    let event = note(1, now(), "x");
    let mut client = relay.connect();
    client.query("s", json!({"kinds": [1]}));
    client.send_text(event_message(&event));
    let kinds = [client.recv(), client.recv()].map(|message| message[0].clone());
    assert!(kinds.contains(&json!("OK")) && kinds.contains(&json!("EVENT")));
    let stored = client.query("t", json!({"ids": [hex_id(&event)]}));
    assert_eq!(stored.len(), 1);
}
