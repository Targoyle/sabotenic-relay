use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use sabotenic_relay::{Relay, StartError};
use serde_json::{Value, json};
use tungstenite::Message;

use crate::common::{
    Client, TestRelay, event_message, note, now, small_config, temporary_dir, wait_until,
};

#[test]
fn 終了の合図のあと_受け取った分を書き終えて_ok_を返してから閉じ_保存した分と一致する() {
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
    let mut acknowledged = BTreeSet::new();
    for client in &mut clients {
        acknowledged.insert(accepted_id(&client.recv()));
    }
    let stopping = std::thread::spawn(move || {
        let started = Instant::now();
        relay.stop();
        (relay, started.elapsed())
    });
    for client in &mut clients {
        let code = loop {
            match client.socket.read() {
                Ok(Message::Text(text)) => {
                    acknowledged.insert(accepted_id(&serde_json::from_str(&text).unwrap()));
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
    let stored: BTreeSet<String> = relay
        .connect()
        .query("s", json!({"kinds": [1]}))
        .iter()
        .map(|event| event["id"].as_str().unwrap().to_owned())
        .collect();
    assert!(acknowledged.len() >= 4, "{}", acknowledged.len());
    assert_eq!(stored, acknowledged);
}

fn accepted_id(ok: &Value) -> String {
    assert_eq!((&ok[0], &ok[2]), (&json!("OK"), &json!(true)), "{ok}");
    ok[1].as_str().unwrap().to_owned()
}

#[test]
fn 使われているアドレスでは起動しない() {
    let relay = TestRelay::start(|_| {});
    let dir = temporary_dir();
    let mut config = small_config(dir.path());
    config.server.listen = relay.listen_address().clone();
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
fn ルートパスで_nip_11_と_websocket_を受理し_他パスは拒否する() {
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
fn 一本の接続で開いた購読は_切れたあとに索引に残らない() {
    let relay = TestRelay::start(|config| {
        config.server.workers = 1;
        config.limits.max_subscription_memory_mib = 1;
        config.limits.max_subscription_memory_percent_per_ip = 0;
        config.limits.max_filter_values_per_connection = 100_000;
    });
    let mut leaving = relay.connect();
    let fit = (0..20)
        .take_while(|sub| opens_large_subscription(&mut leaving, *sub))
        .count();
    assert!((1..20).contains(&fit), "{fit}");

    let mut staying = relay.connect();
    assert!(!opens_large_subscription(&mut staying, 0));
    drop(leaving);
    wait_until("切れた接続の購読が索引から消える", || {
        opens_large_subscription(&mut staying, 0)
    });
    for sub in 1..fit {
        assert!(opens_large_subscription(&mut staying, sub), "{sub}/{fit}");
    }
}

fn opens_large_subscription(client: &mut Client, sub: usize) -> bool {
    let authors: Vec<String> = (0..1500)
        .map(|i| format!("{:064x}", sub * 10_000 + i))
        .collect();
    client.send(json!(["REQ", sub.to_string(), {"authors": authors, "limit": 0}]));
    let reply = client.recv();
    let is_open = reply[0] == "EOSE";
    assert!(is_open || reply[0] == "CLOSED", "{reply}");
    is_open
}

#[cfg(target_os = "linux")]
mod open_files {
    use std::io::{BufRead, BufReader, Lines};
    use std::process::{Child, ChildStderr, Command, Stdio};

    use tempfile::TempDir;
    use tungstenite::Error;

    use crate::common::temporary_dir;

    const MAX_CONNECTIONS: usize = 60;
    const TOO_FEW_FOR_ALL_CONNECTIONS: u64 = 40;
    const SETTINGS: &str = r#"
[server]
listen = "127.0.0.1:0"
workers = 3
[storage]
path = "db"
map_size_mib = 16
write_budget = 128
[limits]
max_connections = 60
max_connections_per_ip = 0
max_filter_values_per_ip = 0
max_subscription_memory_percent_per_ip = 0
write_cost_per_sec_per_ip = 0
write_cost_burst_per_ip = 0
max_stored_mib_per_day_per_ip = 0
"#;

    struct LimitedRelay {
        process: Child,
        address: String,
        warnings: Vec<String>,
        _log: Lines<BufReader<ChildStderr>>,
        _dir: TempDir,
    }

    impl LimitedRelay {
        fn start(soft: u64, hard: u64) -> Self {
            let dir = temporary_dir();
            std::fs::write(dir.path().join("relay.toml"), SETTINGS).unwrap();
            let mut process = Command::new("sh")
                .args([
                    "-c",
                    r#"ulimit -S -n "$0" && ulimit -H -n "$1" && shift && exec "$@""#,
                ])
                .args([soft.to_string(), hard.to_string()])
                .args([
                    env!("CARGO_BIN_EXE_sabotenic-relay"),
                    "--config",
                    "relay.toml",
                ])
                .current_dir(dir.path())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let mut log = BufReader::new(process.stderr.take().unwrap()).lines();
            let mut warnings = Vec::new();
            let address = loop {
                let line = log.next().expect("待ち受けを始めるはず").unwrap();
                match field(&line, "address=") {
                    Some(address) => break address.to_owned(),
                    None if line.contains(" WARN ") => warnings.push(line),
                    None => {}
                }
            };
            Self {
                process,
                address,
                warnings,
                _log: log,
                _dir: dir,
            }
        }

        fn connect(&self) -> Result<impl Sized, u16> {
            match tungstenite::connect(format!("ws://{}/", self.address)) {
                Ok((socket, _)) => Ok(socket),
                Err(Error::Http(response)) => Err(response.status().as_u16()),
                Err(error) => panic!("{error}"),
            }
        }
    }

    impl Drop for LimitedRelay {
        fn drop(&mut self) {
            let _ = self.process.kill();
            let _ = self.process.wait();
        }
    }

    fn field<'a>(line: &'a str, name: &str) -> Option<&'a str> {
        line.split_whitespace()
            .find_map(|word| word.strip_prefix(name))
    }

    #[test]
    fn ファイル記述子が不足していれば必要数を警告し_足りていれば上限まで受理して_503_で拒否する() {
        let short = LimitedRelay::start(TOO_FEW_FOR_ALL_CONNECTIONS, 64);
        let [warning] = short.warnings.as_slice() else {
            panic!("警告は 1 件のはず: {:#?}", short.warnings);
        };
        assert_eq!(field(warning, "limit="), Some("64"));
        let needed = field(warning, "needed=").unwrap();
        let needed = needed.parse().unwrap();

        let enough = LimitedRelay::start(TOO_FEW_FOR_ALL_CONNECTIONS, needed);
        assert!(enough.warnings.is_empty(), "{:#?}", enough.warnings);
        let clients: Vec<_> = (0..MAX_CONNECTIONS)
            .map(|_| enough.connect().unwrap())
            .collect();
        assert_eq!(enough.connect().err(), Some(503));
        drop(clients);

        let one_short = LimitedRelay::start(TOO_FEW_FOR_ALL_CONNECTIONS, needed - 1);
        assert_eq!(one_short.warnings.len(), 1);
    }
}
