use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

use tungstenite::Message;

use crate::common::{note, now, temporary_dir};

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

    let sent = Command::new("kill")
        .args(["-TERM", &relay.id().to_string()])
        .status()
        .unwrap();
    assert!(sent.success());
    assert!(matches!(socket.read(), Ok(Message::Close(_))));
    drop(socket);
    assert!(relay.wait().unwrap().success());
    let rest: Vec<String> = log.map(Result::unwrap).collect();
    assert_eq!(rest.len(), 2, "{rest:#?}");
}
