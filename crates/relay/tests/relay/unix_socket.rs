use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use sabotenic_relay::config::{Config, ListenAddress};
use sabotenic_relay::{Relay, StartError};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::common::{
    Client, Dialed, PATIENCE, TestRelay, exchange, hex_id, note, now, small_config, temporary_dir,
    wait_until,
};

const PLAIN_GET: &str = "GET / HTTP/1.1\r\nHost: relay.example\r\n\r\n";
const GET_INFORMATION: &str =
    "GET / HTTP/1.1\r\nHost: relay.example\r\nAccept: application/nostr+json\r\n\r\n";

struct SocketRelay {
    relay: TestRelay,
    path: PathBuf,
    _dir: TempDir,
}

impl SocketRelay {
    fn start(adjust: impl FnOnce(&mut Config)) -> Self {
        let (dir, path) = short_path();
        let relay = TestRelay::start(|config| {
            config.server.listen = ListenAddress::Unix(path.clone());
            adjust(config);
        });
        Self {
            relay,
            path,
            _dir: dir,
        }
    }

    fn try_connect_with(
        &self,
        headers: &[(&'static str, &str)],
    ) -> Result<Client<UnixStream>, u16> {
        Client::shake_hands(dial(&self.path), headers)
    }

    fn connect(&self) -> Client<UnixStream> {
        self.try_connect_with(&[])
            .unwrap_or_else(|status| panic!("接続できない（{status}）"))
    }
}

fn short_path() -> (TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("relay.sock");
    (dir, path)
}

fn dial(path: &Path) -> UnixStream {
    let stream = UnixStream::connect(path).unwrap();
    stream.wait_at_most(PATIENCE);
    stream
}

#[test]
fn unix_ドメインソケットで投稿_購読_nip_11_を受理し_終了時は_1001_で閉じてファイルを削除する() {
    let mut relay = SocketRelay::start(|_| {});
    assert_eq!(
        relay.relay.listen_address().to_string(),
        format!("unix:{}", relay.path.display())
    );
    let mode = fs::metadata(&relay.path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o660);

    let mut readers: Vec<_> = (0..6).map(|_| relay.connect()).collect();
    for reader in &mut readers {
        assert!(reader.query("s", json!({"kinds": [1]})).is_empty());
    }
    let large = note(1, now(), "x".repeat(100_000));
    relay.connect().publish_accepted(&large);
    for reader in &mut readers {
        assert_eq!(reader.recv()[2]["id"], hex_id(&large));
    }
    let stored = relay.connect().query("s", json!({"ids": [hex_id(&large)]}));
    assert_eq!(stored.len(), 1);

    let document = exchange(dial(&relay.path), GET_INFORMATION);
    let (head, body) = document.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with("HTTP/1.1 200 "), "{head}");
    let information: Value = serde_json::from_str(body).unwrap();
    assert_eq!(information["name"], "sabotenic-relay");

    let stopping = std::thread::spawn(move || {
        relay.relay.stop();
        relay
    });
    for reader in &mut readers {
        assert_eq!(reader.wait_for_close(), Some(1001));
    }
    drop(readers);
    let mut relay = stopping.join().unwrap();
    assert!(!relay.path.exists());

    relay.relay.restart();
    let stored = relay.connect().query("s", json!({"ids": [hex_id(&large)]}));
    assert_eq!(stored.len(), 1);
}

#[test]
fn 待ち受けているリレーがあれば起動せず_先のリレーはそのまま動く() {
    let relay = SocketRelay::start(|_| {});
    let dir = temporary_dir();
    let mut config = small_config(dir.path());
    config.server.listen = ListenAddress::Unix(relay.path.clone());
    let error = Relay::start(config).unwrap_err();
    assert!(matches!(error, StartError::Listen { .. }), "{error}");
    assert!(error.to_string().contains("another process"), "{error}");
    relay.connect().publish_accepted(&note(1, now(), "x"));
}

#[test]
fn 残留ソケットは削除して起動し_非ソケットファイルは削除せず拒否する() {
    let abandoned = SocketRelay::start(|config| {
        let ListenAddress::Unix(path) = &config.server.listen else {
            panic!("Unix ドメインソケットのはず");
        };
        drop(UnixListener::bind(path).unwrap());
    });
    abandoned.connect().publish_accepted(&note(1, now(), "x"));

    let (_socket_dir, path) = short_path();
    fs::write(&path, "大事な中身").unwrap();
    let dir = temporary_dir();
    let mut config = small_config(dir.path());
    config.server.listen = ListenAddress::Unix(path.clone());
    let error = Relay::start(config).unwrap_err();
    assert!(matches!(error, StartError::Listen { .. }), "{error}");
    assert_eq!(fs::read_to_string(&path).unwrap(), "大事な中身");
}

#[test]
fn ヘッダーの接続元で集計し_特定できない要求は拒否する() {
    let relay = SocketRelay::start(|config| {
        config.server.client_ip_header = "x-real-ip".to_owned();
        config.limits.max_connections_per_ip = 1;
    });
    let connect = |address: &str| relay.try_connect_with(&[("X-Real-IP", address)]);
    let first = connect("192.0.2.1").unwrap();
    assert_eq!(connect("192.0.2.1").err(), Some(429));
    let _other = connect("192.0.2.2").unwrap();
    assert_eq!(connect("unknown").err(), Some(400));
    assert_eq!(relay.try_connect_with(&[]).err(), Some(400));
    drop(first);
    wait_until("閉じた接続のスロットが空く", || {
        connect("192.0.2.1").is_ok()
    });
}

#[test]
fn ヘッダー未設定時は全員を同一接続元として集計し_読取前に_429_で拒否する() {
    let relay = SocketRelay::start(|config| {
        config.limits.max_connections_per_ip = 2;
    });
    assert_refuses_the_third_connection(&relay, 429);
}

#[test]
fn 全体の接続数上限を超過したら_503_で拒否する() {
    let relay = SocketRelay::start(|config| {
        config.limits.max_connections = 2;
    });
    assert_refuses_the_third_connection(&relay, 503);
}

fn assert_refuses_the_third_connection(relay: &SocketRelay, status: u16) {
    let first = relay.connect();
    let _second = relay.connect();
    for _ in 0..10 {
        assert_eq!(relay.try_connect_with(&[]).err(), Some(status));
    }
    let response = exchange(dial(&relay.path), PLAIN_GET);
    assert!(
        response.starts_with(&format!("HTTP/1.1 {status} ")),
        "{response}"
    );
    drop(first);
    wait_until("閉じた接続のスロットが空く", || {
        relay.try_connect_with(&[]).is_ok()
    });
}

#[test]
fn 一斉接続しても全接続を受理する() {
    const CONNECTIONS: usize = 400;
    let relay = SocketRelay::start(|config| {
        config.limits.max_connections_per_ip = 0;
    });
    let streams: Vec<_> = (0..CONNECTIONS).map(|_| dial(&relay.path)).collect();
    let clients: Vec<_> = streams
        .into_iter()
        .map(|stream| Client::shake_hands(stream, &[]).ok().unwrap())
        .collect();
    assert_eq!(clients.len(), CONNECTIONS);
}

struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn 強制終了で残ったソケットから起動し直し_sigterm_で終わればファイルを消す() {
    const SETTINGS: &str = r#"
[server]
listen = "unix:relay.sock"
unix_socket_mode = "600"
workers = 2
[storage]
path = "db"
map_size_mib = 16
write_budget = 128
"#;
    let (dir, path) = short_path();
    fs::write(dir.path().join("relay.toml"), SETTINGS).unwrap();
    let start = || {
        let process = Command::new(env!("CARGO_BIN_EXE_sabotenic-relay"))
            .args(["--config", "relay.toml"])
            .current_dir(dir.path())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        wait_until("接続できる", || UnixStream::connect(&path).is_ok());
        Process(process)
    };

    drop(start());
    assert!(path.exists());
    assert!(UnixStream::connect(&path).is_err());

    let mut relay = start();
    let mut client = Client::shake_hands(dial(&path), &[]).ok().unwrap();
    client.publish_accepted(&note(1, now(), "x"));
    let mode = fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let sent = Command::new("kill")
        .args(["-TERM", &relay.0.id().to_string()])
        .status()
        .unwrap();
    assert!(sent.success());
    assert_eq!(client.wait_for_close(), Some(1001));
    drop(client);
    assert!(relay.0.wait().unwrap().success());
    assert!(!path.exists());
}
