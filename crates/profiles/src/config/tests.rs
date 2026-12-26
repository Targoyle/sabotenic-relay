use std::collections::BTreeSet;

use super::*;

const EXAMPLE: &str = include_str!("../../../../config/profiles.example.toml");
const ONE_SOURCE: &str = "[[sources]]\nurl = \"wss://relay.example/\"\n";

fn read(text: &str) -> Result<Config, ConfigError> {
    Config::from_toml(&format!("{ONE_SOURCE}{text}"))
}

fn keys_accepted_in(table: &str) -> BTreeSet<String> {
    match Config::from_toml(&format!("{table}\nunknown = 0\n")) {
        Err(ConfigError::Parse(error)) => {
            let quoted = error.message().split('`').skip(1).step_by(2);
            quoted.skip(1).map(str::to_owned).collect()
        }
        other => panic!("未知の項目としてエラーになるはず: {other:?}"),
    }
}

#[test]
fn 設定サンプルは_取り込み元を除いて既定値と一致する() {
    let example = Config::from_toml(EXAMPLE).unwrap();
    assert_eq!(example.sources.len(), 1);
    let without_sources = Config {
        sources: Vec::new(),
        ..example
    };
    assert_eq!(without_sources, Config::default());
}

#[test]
fn 設定サンプルは全項目を網羅している() {
    let example: toml::Table = EXAMPLE.parse().unwrap();
    let keys = |table: &toml::Table| table.keys().cloned().collect::<BTreeSet<_>>();
    assert_eq!(keys(&example), keys_accepted_in(""));
    for (name, value) in &example {
        let (section, header) = match value {
            toml::Value::Array(tables) => (tables[0].as_table(), format!("[[{name}]]")),
            other => (other.as_table(), format!("[{name}]")),
        };
        assert_eq!(keys(section.unwrap()), keys_accepted_in(&header), "{name}");
    }
}

#[test]
fn 取り込み元は_1_個以上で重複を許さない() {
    assert!(matches!(
        Config::from_toml(""),
        Err(ConfigError::Invalid(_))
    ));
    assert!(matches!(
        Config::from_toml("sources = []\n"),
        Err(ConfigError::Invalid(_))
    ));
    assert_eq!(read("").unwrap().sources.len(), 1);
    let source = |url: &str| format!("[[sources]]\nurl = {url:?}\n");
    assert!(read(&source("wss://other.example/")).is_ok());
    assert!(read(&source("wss://relay.example/path")).is_ok());
    for same in ["wss://relay.example", "wss://RELAY.example:443/"] {
        let error = read(&source(same)).unwrap_err();
        assert!(error.to_string().contains("listed twice"), "{error}");
    }
    let many: String = (0..16)
        .map(|n| source(&format!("wss://{n}.example/")))
        .collect();
    assert!(Config::from_toml(&many).is_ok());
    assert!(read(&many).is_err());
}

#[test]
fn 平文で接続する取り込み元は設定できない() {
    for url in ["ws://relay.example/", "ws://127.0.0.1:7777/"] {
        let text = format!("[[sources]]\nurl = {url:?}\n");
        let error = Config::from_toml(&text).unwrap_err();
        assert!(error.to_string().contains("source url must be"), "{error}");
    }
}

#[test]
fn 未知の項目はどの節でもエラーになる() {
    for text in [
        "[unknown]\n",
        "[wanted]\nmode = \"660\"\n",
        "[relay]\nurl = \"unix:/a\"\n",
        "[limits]\nbatch_wait = 1\n",
        "[log]\nfile = \"x\"\n",
    ] {
        assert!(matches!(read(text), Err(ConfigError::Parse(_))), "{text}");
    }
    let text = "[[sources]]\nurl = \"wss://relay.example/\"\nverify = false\n";
    assert!(Config::from_toml(text).is_err());
}

#[test]
fn 数値は範囲を検査する() {
    for text in [
        "batch_wait_ms = 10001",
        "min_interval_ms = 99",
        "max_authors_per_request = 0",
        "max_authors_per_request = 501",
        "authors_per_day = 0",
        "authors_burst = 0",
        "max_waiting = 0",
        "max_waiting_secs = 0",
        "max_remembered = 49",
        "max_remembered = 1000001",
        "refresh_secs = 0",
        "retry_missing_secs = 0",
        "retry_failed_secs = 0",
        "retry_failed_secs = 31622401",
        "request_timeout_secs = 0",
        "request_timeout_secs = 61",
        "max_message_bytes = 1023",
        "max_message_bytes = 1048577",
        "batch_wait_ms = 1000\nmax_waiting_secs = 1",
        "max_authors_per_request = 500\nmax_message_bytes = 1048576",
    ] {
        let read = read(&format!("[limits]\n{text}\n"));
        assert!(matches!(read, Err(ConfigError::Invalid(_))), "{text}");
    }
    for text in ["max_waiting = -1", "authors_per_day = 4294967296"] {
        let read = read(&format!("[limits]\n{text}\n"));
        assert!(matches!(read, Err(ConfigError::Parse(_))), "{text}");
    }
    assert!(read("[limits]\nbatch_wait_ms = 0\nmin_interval_ms = 100\n").is_ok());
}

#[test]
fn 通知のソケットとリレーのソケットに同じパスは使えない() {
    let text = "[wanted]\nsocket = \"unix:/a.sock\"\n[relay]\naddress = \"unix:/a.sock\"\n";
    assert!(matches!(read(text), Err(ConfigError::Invalid(_))));
}

#[test]
fn リレーに送るヘッダーはテーブルで指定する() {
    let config = read("[relay.headers]\nx-real-ip = \"127.0.0.1\"\n").unwrap();
    assert_ne!(config.relay.headers, RelayHeaders::default());
    assert!(read("[relay.headers]\nupgrade = \"h2c\"\n").is_err());
}
