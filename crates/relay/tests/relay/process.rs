use std::io::{BufRead, BufReader};
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, Stdio};

use serde_json::json;
use tungstenite::Message;

use crate::commands::UNWRITABLE;
use crate::common::{Client, Dialed, PATIENCE, hex_id, note, now, temporary_dir, wait_until};

const SETTINGS: &str = r#"
[server]
listen = "127.0.0.1:0"
workers = 2
pin_workers = true
[storage]
path = "db"
map_size_mib = 16
write_budget = 128
"#;

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn ask_to_stop(relay: &Child) {
    let sent = Command::new("kill")
        .args(["-TERM", &relay.id().to_string()])
        .status()
        .unwrap();
    assert!(sent.success());
}

#[test]
fn 設定警告を出して起動し_sigterm_で正常終了し_既定ログに接続情報を出さない() {
    let dir = temporary_dir();
    std::fs::write(dir.path().join("relay.toml"), SETTINGS).unwrap();
    let mut relay = Command::new(env!("CARGO_BIN_EXE_sabotenic-relay"))
        .args(["--config", "relay.toml"])
        .current_dir(dir.path())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut log = BufReader::new(relay.stderr.take().unwrap()).lines();
    let warning = log.next().unwrap().unwrap();
    assert!(
        warning.contains("server.client_ip_header is empty"),
        "{warning}"
    );
    let address = log
        .by_ref()
        .find_map(|line| {
            let line = line.unwrap();
            line.split_whitespace()
                .find_map(|word| word.strip_prefix("address=").map(str::to_owned))
        })
        .unwrap();

    let (mut socket, _) = tungstenite::connect(format!("ws://{address}/")).unwrap();
    let event = note(1, now(), "x");
    socket
        .send(Message::text(crate::common::event_message(&event)))
        .unwrap();
    socket.send(Message::text("読めないメッセージ")).unwrap();
    for _ in 0..2 {
        assert!(socket.read().unwrap().is_text());
    }

    ask_to_stop(&relay);
    assert!(matches!(socket.read(), Ok(Message::Close(_))));
    drop(socket);
    assert!(relay.wait().unwrap().success());
    let rest: Vec<String> = log.map(Result::unwrap).collect();
    assert_eq!(rest.len(), 2, "{rest:#?}");
}

#[test]
fn 標準エラーに書けなくても_投稿と問い合わせに応答し_sigterm_で正常終了する() {
    for unwritable in UNWRITABLE {
        let (dir, short) = (temporary_dir(), tempfile::tempdir().unwrap());
        let path = short.path().join("relay.sock");
        let listen = format!("unix:{}", path.display());
        let settings = SETTINGS.replace("127.0.0.1:0", &listen) + "[log]\nlevel = \"debug\"\n";
        std::fs::write(dir.path().join("relay.toml"), settings).unwrap();
        let relay = Command::new(env!("CARGO_BIN_EXE_sabotenic-relay"))
            .args(["--config", "relay.toml"])
            .current_dir(dir.path())
            .stderr(unwritable())
            .spawn()
            .unwrap();
        let mut relay = Running(relay);
        let mut stream = None;
        wait_until("待ち受けを開く", || {
            assert_eq!(relay.0.try_wait().unwrap(), None);
            stream = UnixStream::connect(&path).ok();
            stream.is_some()
        });
        let stream = stream.unwrap();
        stream.wait_at_most(PATIENCE);
        let mut client = Client::shake_hands(stream, &[]).unwrap();
        for content in ["a", "b", "c"] {
            let mut event = note(1, now(), content);
            client.publish_accepted(&event);
            let found = client.query("s", json!({"ids": [hex_id(&event)]}));
            assert_eq!(found.len(), 1);
            event.id[0] ^= 1;
            assert!(!client.publish(&event).0);
        }
        assert_eq!(relay.0.try_wait().unwrap(), None);
        ask_to_stop(&relay.0);
        assert!(relay.0.wait().unwrap().success());
    }
}

#[test]
fn 起動の途中や待ち受けを始めた直後に_sigterm_が届いても_正常終了する() {
    for sent_after in ["server.client_ip_header is empty", "started listening"] {
        for _ in 0..5 {
            let dir = temporary_dir();
            std::fs::write(dir.path().join("relay.toml"), SETTINGS).unwrap();
            let relay = Command::new(env!("CARGO_BIN_EXE_sabotenic-relay"))
                .args(["--config", "relay.toml"])
                .current_dir(dir.path())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let mut relay = Running(relay);
            let log = BufReader::new(relay.0.stderr.take().unwrap()).lines();
            let mut log = log.map(Result::unwrap);
            assert!(log.any(|line| line.contains(sent_after)));
            ask_to_stop(&relay.0);
            let last = log.last().unwrap_or_default();
            let status = relay.0.wait().unwrap();
            assert_eq!(status.code(), Some(0), "{sent_after}: {status}: {last}");
            assert!(last.ends_with("stopped"), "{sent_after}: {last}");
        }
    }
}
