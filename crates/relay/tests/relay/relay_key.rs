use std::path::Path;
use std::process::{Command, Output};

use sabotenic_proto::signing::SigningKey;
use sabotenic_proto::{Event, EventLimits, hex};
use sabotenic_relay::config::Config;
use sabotenic_relay::{Draft, NoSecretKey, Relay, StartError, Subject};
use serde_json::{Value, json};

use crate::common::{TestRelay, event_message, note, now, small_config, temporary_dir};
use crate::metrics::{page_where, read_metrics, serve_metrics};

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

#[test]
fn リレーが署名したイベントは_書き込みの計測値に数え_利用者の投稿の結果には数えない() {
    let relay = TestRelay::start(|config| {
        use_key(config);
        serve_metrics(config);
        config.storage.commit_interval_ms = 1_000;
    });
    let mut client = relay.connect();
    assert!(client.query("s", json!({"kinds": [LIST]})).is_empty());
    relay.publish(list("a"));
    client.recv();
    let page = read_metrics(&relay);
    assert_eq!(page.value("sabotenic_commit_events_total"), 1.0);
    assert_eq!(page.value("sabotenic_event_deliveries_total"), 1.0);
    assert_eq!(page.sum("sabotenic_events_total"), 0.0);
    assert_eq!(page.value("sabotenic_event_ok_seconds_count"), 0.0);

    client.send_text(event_message(&note(1, now(), "")));
    page_where(
        &relay,
        "利用者のイベントが書き込みを待つ",
        |page| page.value("sabotenic_write_queue_events") == 1.0,
    );
    assert_eq!(client.recv()[2], true);
    let page = read_metrics(&relay);
    assert_eq!(page.value("sabotenic_write_queue_events"), 0.0);
    assert_eq!(page.labeled("sabotenic_events_total", "stored"), 1.0);
}

#[test]
fn リレーの公開鍵のイベントは_利用者から受け付けず_保存済みのものには重複と答える() {
    const GROUP: u16 = 39000;
    let relay_key = SigningKey::from_bytes([0x0b; 32]).unwrap();
    let other_key = SigningKey::from_seed(1);
    let tags = |id: &str| vec![vec!["d".to_owned(), id.to_owned()]];
    let of_relay = [GROUP, 1, 20001].map(|kind| relay_key.sign_event(now(), kind, tags("a"), ""));
    let of_other = other_key.sign_event(now(), GROUP, tags("a"), "");

    let relay = TestRelay::start(|config| {
        use_key(config);
        serve_metrics(config);
    });
    let mut client = relay.connect();
    let refusal = "blocked: only the relay itself can publish events with its own public key";
    for event in &of_relay {
        assert_eq!(client.publish(event), (false, refusal.to_owned()));
    }
    client.publish_accepted(&of_other);
    let stored = client.query("live", json!({"kinds": [GROUP, 1]}));
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0]["pubkey"], hex::encode(&other_key.pubkey()));
    let refused =
        read_metrics(&relay).labeled("sabotenic_events_refused_total", "author_is_the_relay");
    assert_eq!(refused, 3.0);

    relay.publish(Draft {
        subject: Subject::Address {
            kind: GROUP,
            identifier: "b".to_owned(),
        },
        kind: GROUP,
        tags: tags("b"),
        content: String::new(),
    });
    let published = client.recv()[2].to_string();
    let published = Event::from_json_str(&published, &EventLimits::default()).unwrap();
    let duplicate = "duplicate: already have this event";
    assert_eq!(client.publish(&published), (true, duplicate.to_owned()));

    let without_key = TestRelay::start(|_| {});
    let mut client = without_key.connect();
    for event in of_relay.iter().chain([&of_other]) {
        client.publish_accepted(event);
    }
}

fn created_at(event: &Value) -> u64 {
    event["created_at"].as_u64().unwrap()
}
