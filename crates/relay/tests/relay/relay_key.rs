use std::path::Path;
use std::process::{Command, Output};

use sabotenic_proto::{Event, EventLimits, hex};
use sabotenic_relay::config::Config;
use sabotenic_relay::{Draft, NoSecretKey, Relay, StartError, Subject};
use serde_json::{Value, json};

use crate::common::{TestRelay, now, small_config, temporary_dir};

const LIST: u16 = 13534;

fn relay_command(folder: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sabotenic-relay"))
        .args(args)
        .current_dir(folder)
        .output()
        .unwrap()
}

fn shown(output: &Output) -> String {
    let (stdout, stderr) = (&output.stdout, &output.stderr);
    format!(
        "{}{}",
        String::from_utf8_lossy(stdout),
        String::from_utf8_lossy(stderr)
    )
}

pub fn use_key(config: &mut Config) {
    let path = config.storage.path.with_file_name("relay.key");
    std::fs::write(&path, "0b".repeat(32)).unwrap();
    config.server.secret_key_file = path;
}

fn list(member: &str) -> Draft {
    Draft {
        subject: Subject::Address {
            kind: LIST,
            identifier: String::new(),
        },
        kind: LIST,
        tags: vec![
            vec!["-".to_owned()],
            vec!["member".to_owned(), member.to_owned()],
        ],
        content: String::new(),
    }
}

#[test]
fn 鍵を作るコマンドは公開鍵だけを表示し_その鍵で起動すると_nip_11_の_self_になる() {
    let dir = temporary_dir();
    let made = relay_command(dir.path(), &["generate-key", "relay.key"]);
    assert!(made.status.success(), "{}", shown(&made));
    let secret = std::fs::read_to_string(dir.path().join("relay.key")).unwrap();
    let output = shown(&made);
    assert!(!output.contains(secret.trim()), "{output}");
    let pubkey = output.trim().strip_prefix("public key: ").unwrap();
    assert_eq!(pubkey.len(), 64);

    let relay = TestRelay::start(|config| {
        config.server.secret_key_file = dir.path().join("relay.key");
    });
    assert_eq!(relay.information()["self"], pubkey);

    let again = relay_command(dir.path(), &["generate-key", "relay.key"]);
    assert!(!again.status.success());
    let kept = std::fs::read_to_string(dir.path().join("relay.key")).unwrap();
    assert_eq!(kept, secret);
    for args in [&["generate-key"][..], &["generate-key", "a", "b"]] {
        assert_eq!(relay_command(dir.path(), args).status.code(), Some(2));
    }
    assert!(!dir.path().join("a").exists());
}

#[test]
fn 鍵を設定しなければ_self_を示さず_イベントに署名できない() {
    let dir = temporary_dir();
    let relay = Relay::start(small_config(dir.path())).unwrap();
    assert_eq!(relay.publish(list("a")), Err(NoSecretKey));
    drop(relay);
    let relay = TestRelay::start(|_| {});
    assert!(relay.information().get("self").is_none());
}

#[test]
fn 鍵のファイルに誤りがあれば起動せず_設定の確認でも値を示さずにエラーにする() {
    let dir = temporary_dir();
    let secret = "0b".repeat(31);
    std::fs::write(dir.path().join("relay.key"), &secret).unwrap();
    let mut config = small_config(dir.path());
    config.server.secret_key_file = dir.path().join("relay.key");
    let error = Relay::start(config).unwrap_err();
    assert!(matches!(error, StartError::Config(_)), "{error}");
    assert!(!format!("{error} {error:?}").contains(&secret[..8]));

    let settings = "[server]\nsecret_key_file = \"relay.key\"\n";
    std::fs::write(dir.path().join("relay.toml"), settings).unwrap();
    let checked = relay_command(dir.path(), &["--check-config", "--config", "relay.toml"]);
    assert_eq!(checked.status.code(), Some(2));
    let output = shown(&checked);
    assert!(output.contains("relay.key"), "{output}");
    assert!(!output.contains(&secret[..8]), "{output}");
}

#[test]
fn リレーが署名したイベントは_利用者向けの制限を受けずに保存と配信をし_同じ秒の更新も新しいほうが残る()
 {
    let mut relay = TestRelay::start(|config| {
        use_key(config);
        config.limits.allowed_kinds = vec![1];
        config.limits.max_event_tags = 1;
    });
    let mut reader = relay.connect();
    let filter = json!({"kinds": [LIST]});
    assert!(reader.query("s", filter.clone()).is_empty());

    relay.publish(list("a"));
    let first = reader.recv()[2].clone();
    for member in ["b", "c", "d"] {
        relay.publish(list(member));
    }
    let mut last = first.clone();
    while last["tags"][1][1] != "d" {
        let next = reader.recv()[2].clone();
        assert!(created_at(&next) > created_at(&last), "{last} {next}");
        last = next;
    }
    assert_eq!(relay.connect().query("t", filter.clone()), [last.clone()]);
    let event = Event::from_json_str(&last.to_string(), &EventLimits::default()).unwrap();
    event.verify(&mut Vec::new()).unwrap();
    assert!(event.created_at.abs_diff(now()) <= 5);
    relay.publish(list("e"));
    relay.restart();

    let mut reader = relay.connect();
    let kept = reader.query("s", filter);
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0]["tags"][1][1], "e");
    assert_eq!(kept[0]["pubkey"], hex::encode(&event.pubkey));
    assert!(created_at(&kept[0]) > event.created_at);
    relay.publish(list("e"));
    reader.expect_silence();
}

fn created_at(event: &Value) -> u64 {
    event["created_at"].as_u64().unwrap()
}
