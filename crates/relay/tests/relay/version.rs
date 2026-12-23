use std::process::Command;

use serde_json::Value;

use crate::common::TestRelay;

#[test]
fn リレーの情報のバージョンは_コマンドが表示するものと同じ() {
    let relay = TestRelay::start(|config| {
        config.info.software = "https://relay.example/software".to_owned();
    });
    let response = relay
        .http("GET / HTTP/1.1\r\nHost: relay.example\r\nAccept: application/nostr+json\r\n\r\n");
    let (_, body) = response.split_once("\r\n\r\n").unwrap();
    let information: Value = serde_json::from_str(body).unwrap();
    assert_eq!(information["software"], "https://relay.example/software");

    let version = information["version"].as_str().unwrap();
    assert_eq!(
        version.split('+').next(),
        Some(env!("CARGO_PKG_VERSION")),
        "{version}"
    );
    let shown = Command::new(env!("CARGO_BIN_EXE_sabotenic-relay"))
        .arg("--version")
        .output()
        .unwrap();
    assert!(shown.status.success());
    assert_eq!(
        String::from_utf8(shown.stdout).unwrap(),
        format!("sabotenic-relay {version}\n")
    );
}
