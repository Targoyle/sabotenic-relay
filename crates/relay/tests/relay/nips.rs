use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

use sabotenic_proto::Event;
use sabotenic_proto::signing::SigningKey;
use sabotenic_relay::config::{Config, PublicUrl};
use serde_json::{Value, json};

use crate::common::*;
use crate::groups::support_groups;

type Switch = fn(&mut Config, bool);

fn enable_authentication(config: &mut Config) {
    config.nips.nip42 = true;
    let url = "wss://relay.example/".to_owned();
    config.server.public_url = Some(PublicUrl::try_from(url).unwrap());
}

const SWITCHES: [(u16, Switch); 18] = [
    (4, |config, is_enabled| {
        enable_authentication(config);
        config.nips.nip04 = is_enabled;
    }),
    (9, |config, is_enabled| config.nips.nip09 = is_enabled),
    (13, |config, is_enabled| {
        config.nips.nip13 = is_enabled;
        config.limits.min_pow_difficulty = u32::from(is_enabled);
    }),
    (17, |config, is_enabled| {
        enable_authentication(config);
        config.nips.nip59 = is_enabled;
    }),
    (29, |config, is_enabled| {
        support_groups(config);
        config.nips.nip29 = is_enabled;
    }),
    (37, |config, is_enabled| {
        enable_authentication(config);
        config.nips.nip37 = is_enabled;
    }),
    (40, |config, is_enabled| config.nips.nip40 = is_enabled),
    (42, |config, is_enabled| {
        enable_authentication(config);
        config.nips.nip42 = is_enabled;
    }),
    (45, |config, is_enabled| config.nips.nip45 = is_enabled),
    (50, |config, is_enabled| config.nips.nip50 = is_enabled),
    (59, |config, is_enabled| {
        enable_authentication(config);
        config.nips.nip59 = is_enabled;
    }),
    (62, |config, is_enabled| {
        config.nips.nip62 = is_enabled;
        config.server.public_url = PublicUrl::try_from("wss://relay.example/".to_owned()).ok();
    }),
    (67, |config, is_enabled| config.nips.nip67 = is_enabled),
    (70, |config, is_enabled| config.nips.nip70 = is_enabled),
    (77, |config, is_enabled| config.nips.nip77 = is_enabled),
    (78, |config, is_enabled| {
        enable_authentication(config);
        config.nips.nip78 = is_enabled;
    }),
    (86, switch_management),
    (98, switch_management),
];

fn switch_management(config: &mut Config, is_enabled: bool) {
    config.nips.nip86 = is_enabled;
    config.server.public_url = Some("wss://relay.example".to_owned().try_into().unwrap());
    config.management.admins = vec![[1; 32]];
    config.management.state_file = config.storage.path.with_file_name("management.json");
}

fn event_of(seed: u64, kind: u16, tags: &[[&str; 2]]) -> Event {
    let tags = tags
        .iter()
        .map(|tag| tag.map(str::to_owned).to_vec())
        .collect();
    SigningKey::from_seed(seed).sign_event(now(), kind, tags, "")
}

fn stored_ids(client: &mut Client) -> Vec<Value> {
    let events = client.query("stored", json!({"limit": 500}));
    client.close_subscription("stored");
    events.iter().map(|event| event["id"].clone()).collect()
}

#[test]
fn supported_nips_は_フラグで有効にした番号だけを含む() {
    for (number, switch) in SWITCHES {
        for is_enabled in [true, false] {
            let relay = TestRelay::start(|config| switch(config, is_enabled));
            let information = relay.information();
            let supported = information["supported_nips"].as_array().unwrap();
            assert_eq!(supported.contains(&json!(number)), is_enabled, "{number}");
            for always in [1, 11] {
                assert!(supported.contains(&json!(always)), "{supported:?}");
            }
        }
    }
}

#[test]
fn nip_09_を無効にすると_削除依頼を保存するだけで_有効に戻すと以前のマーカーを適用する() {
    let mut relay = TestRelay::start(|_| {});
    let note = |content: &str| note(1, now() - 10, content);
    let [first, second, third] = ["1", "2", "3"].map(note);
    let request = |target: &Event| event_of(1, 5, &[["e", &hex_id(target)]]);
    let (request_of_second, request_of_third) = (request(&second), request(&third));

    let mut client = relay.connect();
    client.publish_accepted(&first);
    client.publish_accepted(&second);
    client.publish_accepted(&request_of_second);
    assert_eq!(stored_ids(&mut client).len(), 2);
    assert!(client.publish(&second).1.starts_with("blocked: "));

    relay.adjust(|config| config.nips.nip09 = false);
    relay.restart();
    let mut client = relay.connect();
    client.publish_accepted(&third);
    client.publish_accepted(&request_of_third);
    let stored = stored_ids(&mut client);
    assert_eq!(stored.len(), 4);
    for event in [&first, &third, &request_of_second, &request_of_third] {
        assert!(stored.contains(&json!(hex_id(event))));
    }

    relay.adjust(|config| config.nips.nip09 = true);
    relay.restart();
    let mut client = relay.connect();
    assert!(client.publish(&second).1.starts_with("blocked: "));
    assert_eq!(stored_ids(&mut client).len(), 4);
}

#[test]
fn nip_13_を無効にすると_難易度を確認しない() {
    let lazy = (1..)
        .map(|seed| event_of(seed, 1, &[]))
        .find(|event| event.id[0] >= 0x80)
        .unwrap();
    for is_enabled in [true, false] {
        let relay = TestRelay::start(|config| {
            config.nips.nip13 = is_enabled;
            config.limits.min_pow_difficulty = u32::from(is_enabled);
        });
        let (accepted, reason) = relay.connect().publish(&lazy);
        assert_eq!(accepted, !is_enabled);
        assert_eq!(reason.starts_with("pow: "), is_enabled, "{reason}");
    }
}

#[test]
fn nip_40_を無効にすると_期限を過ぎたイベントも受理して返す() {
    let expired = event_of(1, 1, &[["expiration", "1"]]);
    for is_enabled in [true, false] {
        let relay = TestRelay::start(|config| {
            config.nips.nip40 = is_enabled;
            config.storage.expiration_sweep_secs = 1;
        });
        let mut client = relay.connect();
        let (accepted, reason) = client.publish(&expired);
        assert_eq!(accepted, !is_enabled);
        assert_eq!(reason.starts_with("invalid: "), is_enabled, "{reason}");
        let expected = match is_enabled {
            true => vec![],
            false => vec![json!(hex_id(&expired))],
        };
        assert_eq!(stored_ids(&mut client), expected);
    }
}

#[test]
fn nip_45_を無効にすると_count_を_closed_で拒否し_購読には影響しない() {
    for is_enabled in [true, false] {
        let relay = TestRelay::start(|config| config.nips.nip45 = is_enabled);
        let mut client = relay.connect();
        assert!(client.query("s", json!({"kinds": [1]})).is_empty());
        client.send(json!(["COUNT", "s", {"kinds": [1]}]));
        let expected = match is_enabled {
            true => json!(["COUNT", "s", {"count": 0}]),
            false => json!([
                "CLOSED",
                "s",
                "unsupported: this relay does not support COUNT"
            ]),
        };
        assert_eq!(client.recv(), expected);
        let event = event_of(1, 1, &[]);
        relay.connect().publish_accepted(&event);
        assert_eq!(client.recv()[2]["id"], hex_id(&event));
    }
}

#[test]
fn nip_50_を無効にすると_search_を含む_req_を拒否する() {
    for is_enabled in [true, false] {
        let relay = TestRelay::start(|config| config.nips.nip50 = is_enabled);
        let mut client = relay.connect();
        client.send(json!(["REQ", "s", {"search": "nostr"}]));
        let expected = match is_enabled {
            true => json!(["EOSE", "s"]),
            false => json!(["CLOSED", "s", "unsupported: filter contains `search`"]),
        };
        assert_eq!(client.recv(), expected);
    }
}

#[test]
fn nip_67_を無効にすると_eose_に何も付けない() {
    for is_enabled in [true, false] {
        let relay = TestRelay::start(|config| config.nips.nip67 = is_enabled);
        let mut client = relay.connect();
        for seed in 1..=2 {
            client.publish_accepted(&event_of(seed, 1, &[]));
        }
        for (filter, sent, hint) in [
            (json!({"kinds": [1]}), 2, "finish"),
            (json!({"kinds": [1], "limit": 1}), 1, "more"),
            (json!({"kinds": []}), 0, "finish"),
        ] {
            client.send(json!(["REQ", "s", filter]));
            for _ in 0..sent {
                assert_eq!(client.recv()[0], "EVENT");
            }
            let expected = match is_enabled {
                true => json!(["EOSE", "s", [hint]]),
                false => json!(["EOSE", "s"]),
            };
            assert_eq!(client.recv(), expected);
            client.close_subscription("s");
        }
    }
}

#[test]
fn nip_70_を無効にしても_保護されたイベントを拒否する() {
    for is_enabled in [true, false] {
        let relay = TestRelay::start(|config| config.nips.nip70 = is_enabled);
        let (accepted, reason) = relay.connect().publish(&event_of(1, 1, &[["-", ""]]));
        assert!(!accepted && reason.starts_with("blocked: "), "{reason}");
    }
}

#[test]
fn 起動時のログと設定の確認の出力に_有効な_nip_を載せる() {
    let dir = temporary_dir();
    let settings = "[nips]\nnip09 = false\nnip50 = true\n[server]\nlisten = \"127.0.0.1:0\"\nworkers = 1\n\
        [storage]\nmap_size_mib = 16\nwrite_budget = 128\n";
    std::fs::write(dir.path().join("relay.toml"), settings).unwrap();
    let config = Config::from_toml(settings).unwrap();
    let supported = format!("{:?}", config.nips.supported());
    assert!(supported.contains("50") && !supported.contains(" 9,"));
    let command = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_sabotenic-relay"));
        command
            .args(["--config", "relay.toml"])
            .current_dir(dir.path());
        command
    };

    let checked = command().arg("--check-config").output().unwrap();
    assert!(checked.status.success());
    let output = String::from_utf8(checked.stdout).unwrap();
    let expected = format!("supported NIPs: {supported}");
    assert!(output.lines().any(|line| line == expected), "{output}");

    let mut relay = command().stderr(Stdio::piped()).spawn().unwrap();
    let mut log = BufReader::new(relay.stderr.take().unwrap())
        .lines()
        .map(Result::unwrap);
    let line = log.find(|line| line.contains("supported NIPs"));
    relay.kill().unwrap();
    relay.wait().unwrap();
    assert!(line.unwrap().contains(&supported));
}
