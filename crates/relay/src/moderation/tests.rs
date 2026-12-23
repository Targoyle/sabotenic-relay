use std::path::PathBuf;
use std::sync::mpsc::TryRecvError;

use proptest::prelude::*;
use sabotenic_proto::signing::SigningKey;
use serde_json::{Value, json};

use super::file::StateFile;
use super::state::{ListIsFull, MAX_ENTRIES_PER_LIST};
use super::*;
use crate::test_support::{TemporaryDir, temporary_dir};

struct Stage {
    config: Config,
    dir: TemporaryDir,
}

fn stage() -> Stage {
    let dir = temporary_dir();
    let mut config = Config::default();
    config.management.state_file = dir.path().join("management.json");
    Stage { config, dir }
}

impl Stage {
    fn open(&self) -> Moderation {
        Moderation::open(&self.config, None).unwrap()
    }

    fn path(&self) -> &PathBuf {
        &self.config.management.state_file
    }

    fn is_refused(&self, saved: &str) -> bool {
        std::fs::write(self.path(), saved).unwrap();
        assert_eq!(
            Moderation::open(&self.config, None).is_err(),
            Moderation::check_file(&self.config).is_err()
        );
        Moderation::open(&self.config, None).is_err()
    }
}

fn event(seed: u8, kind: u16) -> Event {
    SigningKey::from_seed(seed.into()).sign_event(1, kind, vec![], "")
}

fn decide_pubkey(moderation: &Moderation, decision: Decision, event: &Event) {
    let key = event.pubkey.into();
    moderation
        .change(|state| state.pubkeys.decide(decision, key, String::new()))
        .unwrap();
}

fn decide_event(moderation: &Moderation, decision: Decision, event: &Event) {
    let key = event.id.into();
    moderation
        .change(|state| state.events.decide(decision, key, String::new()))
        .unwrap();
}

fn decide_kind(moderation: &Moderation, decision: Decision, kind: u16) {
    moderation
        .change(|state| state.kinds.decide(decision, kind, String::new()))
        .unwrap();
}

#[test]
fn 何も変更していない間は_設定した_kind_だけで判定する() {
    let moderation = Moderation::open(&Config::default(), None).unwrap();
    let note = event(1, 1);
    assert_eq!(moderation.refuse(&[], &note), None);
    assert_eq!(moderation.refuse(&[1, 7], &note), None);
    let refused = Some(EventRefusal::KindNotAllowed);
    assert_eq!(moderation.refuse(&[7], &note), refused);
    assert!(!moderation.rules.judges_events.load(Ordering::Acquire));
}

#[test]
fn 公開鍵の禁止は_禁止した公開鍵だけに効き_解除できる() {
    let moderation = Moderation::open(&Config::default(), None).unwrap();
    let (banned, other) = (event(1, 1), event(2, 1));
    decide_pubkey(&moderation, Decision::Ban, &banned);
    let refused = Some(EventRefusal::PubkeyBanned);
    assert_eq!(moderation.refuse(&[], &banned), refused);
    assert_eq!(moderation.refuse(&[], &other), None);
    decide_pubkey(&moderation, Decision::Unban, &banned);
    assert_eq!(moderation.refuse(&[], &banned), None);
    assert!(!moderation.read(|state| state.pubkeys.allows(&banned.pubkey.into())));
}

#[test]
fn 許可した公開鍵の一覧は_設定で選ばない限り_ほかの公開鍵を締め出さない() {
    let mut stage = stage();
    let (allowed, other) = (event(1, 1), event(2, 1));
    let moderation = stage.open();
    decide_pubkey(&moderation, Decision::Allow, &allowed);
    assert_eq!(moderation.refuse(&[], &other), None);

    stage.config.management.only_allowed_pubkeys_can_write = true;
    let moderation = stage.open();
    let refused = Some(EventRefusal::PubkeyNotAllowed);
    assert_eq!(moderation.refuse(&[], &allowed), None);
    assert_eq!(moderation.refuse(&[], &other), refused);
    decide_pubkey(&moderation, Decision::Unallow, &allowed);
    assert_eq!(moderation.refuse(&[], &allowed), refused);
}

#[test]
fn イベントの判断は_公開鍵と_kind_の判断より優先する() {
    let mut stage = stage();
    stage.config.management.only_allowed_pubkeys_can_write = true;
    let moderation = stage.open();
    let event = event(1, 1);
    decide_kind(&moderation, Decision::Ban, 1);
    decide_event(&moderation, Decision::Allow, &event);
    assert_eq!(moderation.refuse(&[7], &event), None);
    decide_pubkey(&moderation, Decision::Ban, &event);
    assert_eq!(moderation.refuse(&[7], &event), None);
    decide_event(&moderation, Decision::Ban, &event);
    let refused = Some(EventRefusal::EventBanned);
    assert_eq!(moderation.refuse(&[], &event), refused);
    assert!(!moderation.read(|state| state.events.allows(&event.id.into())));
    decide_event(&moderation, Decision::Unban, &event);
    let refused = Some(EventRefusal::PubkeyBanned);
    assert_eq!(moderation.refuse(&[], &event), refused);
}

#[test]
fn kind_の変更は設定より優先し_変更していない_kind_には設定が効く() {
    let moderation = Moderation::open(&Config::default(), None).unwrap();
    let configured = [1, 7];
    let refused = Some(EventRefusal::KindNotAllowed);
    decide_kind(&moderation, Decision::Ban, 7);
    decide_kind(&moderation, Decision::Allow, 30023);
    for (kind, expected) in [(1, None), (7, refused), (30023, None), (6, refused)] {
        let event = event(1, kind);
        assert_eq!(moderation.refuse(&configured, &event), expected, "{kind}");
    }
    decide_kind(&moderation, Decision::Allow, 7);
    assert_eq!(moderation.refuse(&configured, &event(1, 7)), None);
}

#[test]
fn 変更はファイルに残り_開き直しても同じ状態になる() {
    let stage = stage();
    let banned = event(1, 1);
    let moderation = stage.open();
    assert!(!stage.path().exists());
    decide_pubkey(&moderation, Decision::Ban, &banned);
    moderation
        .change(|state| {
            state.last_authorized_at = 1234;
            state.name = Some("別の名前".to_owned());
            state.kinds.decide(Decision::Ban, 4, String::new())?;
            state.block_ip("2001:db8::1".parse().unwrap(), "spam \"x\"".to_owned())
        })
        .unwrap();
    let reopened = stage.open();
    assert_eq!(reopened.read(State::clone), moderation.read(State::clone));
    assert_eq!(reopened.information(), moderation.information());
    assert_eq!(reopened.last_authorized_at(), 1234);
    let refused = Some(EventRefusal::PubkeyBanned);
    assert_eq!(reopened.refuse(&[], &banned), refused);

    let folder = std::fs::read_dir(stage.dir.path()).unwrap();
    let names: Vec<_> = folder.map(|entry| entry.unwrap().file_name()).collect();
    assert_eq!(names, ["management.json"]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(stage.path())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[test]
fn 保存できない変更は取り消し_判定も応答も変えない() {
    let stage = stage();
    let moderation = stage.open();
    let event = event(1, 1);
    decide_pubkey(&moderation, Decision::Allow, &event);
    let (before, information) = (moderation.read(State::clone), moderation.information());
    std::fs::remove_file(stage.path()).unwrap();
    std::fs::create_dir(stage.path()).unwrap();
    std::fs::write(stage.path().join("occupied"), "").unwrap();
    let result = moderation.change(|state| {
        state.name = Some("changed".to_owned());
        state
            .pubkeys
            .decide(Decision::Ban, event.pubkey.into(), String::new())
    });
    assert!(matches!(result, Err(ChangeError::NotSaved(_))));
    assert_eq!(moderation.read(State::clone), before);
    assert_eq!(moderation.information(), information);
    assert_eq!(moderation.refuse(&[], &event), None);
}

#[test]
fn 起動時に拒否する内容は_保存もしない() {
    let stage = stage();
    let moderation = stage.open();
    decide_pubkey(&moderation, Decision::Ban, &event(1, 1));
    let before = moderation.read(State::clone);
    let result = moderation.change(|state| {
        state
            .events
            .decide(Decision::Ban, [1; 32].into(), "a\nb".to_owned())
    });
    assert!(matches!(result, Err(ChangeError::NotSaved(_))));
    assert_eq!(moderation.read(State::clone), before);
    assert_eq!(stage.open().read(State::clone), before);
}

#[test]
fn 変更の中で拒否した場合は理由を返し_途中までの変更を残さない() {
    let stage = stage();
    let moderation = stage.open();
    let refused = moderation.change(|state| {
        state.last_authorized_at = 1;
        Err::<(), _>("already a member")
    });
    assert!(matches!(
        refused,
        Err(ChangeError::Refused("already a member"))
    ));
    assert_eq!(moderation.read(State::clone), State::default());
    assert!(!stage.path().exists());
    let previous = moderation.change(|state| {
        let previous = state.last_authorized_at;
        state.last_authorized_at = 2;
        Ok::<_, ListIsFull>(previous)
    });
    assert_eq!(previous.unwrap(), 0);
    assert_eq!(moderation.last_authorized_at(), 2);
}

#[test]
fn 最初の形式で保存したファイルを読み込める() {
    let stage = stage();
    let saved = json!({
        "version": 1,
        "last_authorized_at": 1234,
        "name": "relay",
        "description": null,
        "icon": null,
        "pubkeys": {"banned": {"01".repeat(32): "spam"}, "allowed": {"02".repeat(32): ""}},
        "events": {"banned": {}, "allowed": {"03".repeat(32): ""}},
        "kinds": {"banned": {"4": ""}, "allowed": {"30023": ""}},
        "blocked_ips": {"192.0.2.1": "", "2001:db8::": "spam"},
    });
    std::fs::write(stage.path(), saved.to_string()).unwrap();
    let ban = |reason: &str| (Decision::Ban, reason.to_owned());
    let allow = || (Decision::Allow, String::new());
    let mut expected = State::default();
    expected.last_authorized_at = 1234;
    expected.name = Some("relay".to_owned());
    for (byte, (decision, reason)) in [(1, ban("spam")), (2, allow())] {
        let key = [byte; 32].into();
        expected.pubkeys.decide(decision, key, reason).unwrap();
    }
    for (kind, (decision, reason)) in [(4, ban("")), (30023, allow())] {
        expected.kinds.decide(decision, kind, reason).unwrap();
    }
    let event = [3; 32].into();
    let (decision, reason) = allow();
    expected.events.decide(decision, event, reason).unwrap();
    for (address, reason) in [("192.0.2.1", ""), ("2001:db8::", "spam")] {
        let address = address.parse().unwrap();
        expected.block_ip(address, reason.to_owned()).unwrap();
    }
    assert_eq!(stage.open().read(State::clone), expected);
}

#[test]
fn 管理_api_を有効にすると_起動時に状態のファイルを作れるか確認する() {
    let mut stage = stage();
    stage.config.nips.nip86 = true;
    stage.config.management.state_file = stage.dir.path().join("new").join("management.json");
    stage.open();
    assert!(stage.path().exists());

    let occupied = stage.dir.path().join("file");
    std::fs::write(&occupied, "").unwrap();
    stage.config.management.state_file = occupied.join("management.json");
    assert!(Moderation::open(&stage.config, None).is_err());
}

fn with_membership(stage: &mut Stage) {
    stage.config.nips.nip43 = true;
    stage.config.nips.nip42 = true;
    stage.config.server.public_url = Some("wss://relay.example".to_owned().try_into().unwrap());
}

fn king() -> Role {
    Role {
        label: Some("king".to_owned()),
        description: None,
        color: Some(37),
        order: Some(-1),
    }
}

#[test]
fn ロールと招待コードは保存され_無い間はファイルに項目を書かない() {
    let stage = stage();
    let moderation = stage.open();
    let member = event(1, 1);
    decide_pubkey(&moderation, Decision::Allow, &member);
    let saved = std::fs::read_to_string(stage.path()).unwrap();
    assert!(!saved.contains("membership"), "{saved}");
    let claim = Claim::new("invite-code").unwrap();
    moderation
        .change(|state| {
            state.membership.create_role("a".to_owned(), king())?;
            state.assign_role(member.pubkey.into(), "a".to_owned())?;
            state.membership.add_claim(claim.clone())
        })
        .unwrap();
    let reopened = stage.open();
    assert_eq!(reopened.read(State::clone), moderation.read(State::clone));
    assert!(reopened.read(|state| state.membership.accepts("invite-code")));
    let shown = format!("{:?}", reopened.read(State::clone));
    assert!(!shown.contains("invite-code"), "{shown}");
}

#[test]
fn メンバーの一覧と合わない割り当てや_不正なロールのファイルは読み込まない() {
    let stage = stage();
    let moderation = stage.open();
    let member = event(1, 1);
    let key = Key::from(member.pubkey).to_string();
    decide_pubkey(&moderation, Decision::Allow, &member);
    moderation
        .change(|state| {
            state.membership.create_role("a".to_owned(), king())?;
            state.assign_role(member.pubkey.into(), "a".to_owned())
        })
        .unwrap();
    let saved = std::fs::read_to_string(stage.path()).unwrap();
    let edited = |edit: &dyn Fn(&mut Value)| {
        let mut state: Value = serde_json::from_str(&saved).unwrap();
        edit(&mut state);
        state.to_string()
    };
    assert!(!stage.is_refused(&saved));
    for broken in [
        edited(&|state| state["pubkeys"]["allowed"] = json!({})),
        edited(&|state| state["membership"]["roles"] = json!({})),
        edited(&|state| state["membership"]["assigned"][&key] = json!(["b"])),
        edited(&|state| state["membership"]["roles"]["a"]["color"] = json!(361)),
        edited(&|state| state["membership"]["roles"]["a"]["label"] = json!("a\nb")),
        edited(&|state| state["membership"]["claims"] = json!(["short"])),
        edited(&|state| state["membership"]["unknown"] = json!([])),
    ] {
        assert!(stage.is_refused(&broken), "{broken}");
    }
}

#[test]
fn 判定の規則だけを使い続けても_発行のスレッドへの送信側は残らない() {
    let stage = stage();
    let (publisher, recorded) = Publisher::recording();
    let identity = Identity {
        pubkey: [9; 32],
        publisher,
    };
    let moderation = Moderation::open(&stage.config, Some(identity)).unwrap();
    let rules = moderation.rules();
    let banned = event(1, 1);
    decide_pubkey(&moderation, Decision::Ban, &banned);
    drop(moderation);
    assert_eq!(recorded.try_recv(), Err(TryRecvError::Disconnected));
    assert_eq!(rules.refuse(&[], &banned), Some(EventRefusal::PubkeyBanned));
}

#[test]
fn nip43_が無効なら_鍵があっても許可の一覧を発行しない() {
    let stage = stage();
    let (publisher, recorded) = Publisher::recording();
    let identity = Identity {
        pubkey: SigningKey::from_seed(9).pubkey(),
        publisher,
    };
    let moderation = Moderation::open(&stage.config, Some(identity)).unwrap();
    decide_pubkey(&moderation, Decision::Allow, &event(1, 1));
    decide_pubkey(&moderation, Decision::Unallow, &event(1, 1));
    assert!(recorded.try_recv().is_err());
}

#[test]
fn 保存できた変更だけを_リレーのイベントとして発行する() {
    let mut stage = stage();
    with_membership(&mut stage);
    let (publisher, recorded) = Publisher::recording();
    let identity = Identity {
        pubkey: SigningKey::from_seed(9).pubkey(),
        publisher,
    };
    let moderation = Moderation::open(&stage.config, Some(identity)).unwrap();
    assert!(stage.path().exists());
    let kinds = || {
        recorded
            .try_iter()
            .map(|draft| draft.kind)
            .collect::<Vec<_>>()
    };
    decide_pubkey(&moderation, Decision::Allow, &event(1, 1));
    let mut published = kinds();
    published.sort_unstable();
    assert_eq!(published, [8000, 13534]);
    decide_kind(&moderation, Decision::Ban, 7);
    assert_eq!(kinds(), [0u16; 0]);
    let invalid = "a\nb".to_owned();
    let result = moderation.change(|state| {
        state
            .pubkeys
            .decide(Decision::Allow, [2; 32].into(), invalid)
    });
    assert!(matches!(result, Err(ChangeError::NotSaved(_))));
    assert_eq!(kinds(), [0u16; 0]);
    decide_pubkey(&moderation, Decision::Ban, &event(1, 1));
    let mut published = kinds();
    published.sort_unstable();
    assert_eq!(published, [8001, 13534]);
}

#[test]
fn 壊れたファイルでは起動しない() {
    let stage = stage();
    let moderation = stage.open();
    decide_pubkey(&moderation, Decision::Ban, &event(1, 1));
    let saved = std::fs::read_to_string(stage.path()).unwrap();
    assert!(!stage.is_refused(&saved));
    let key = Key::from(event(1, 1).pubkey).to_string();
    let edited = |edit: &dyn Fn(&mut Value)| {
        let mut state: Value = serde_json::from_str(&saved).unwrap();
        edit(&mut state);
        state.to_string()
    };
    for broken in [
        String::new(),
        "{}".to_owned(),
        saved[..saved.len() / 2].to_owned(),
        format!("{saved}{saved}"),
        edited(&|state| state["version"] = json!(2)),
        edited(&|state| state["unknown"] = json!(1)),
        edited(&|state| state["pubkeys"]["allowed"][&key] = json!("")),
        edited(&|state| state["pubkeys"]["banned"]["0A"] = json!("")),
        edited(&|state| state["pubkeys"]["banned"][&key] = json!("a\nb")),
        edited(&|state| state["pubkeys"]["banned"][&key] = json!("x".repeat(513))),
        edited(&|state| state["kinds"]["banned"]["65536"] = json!("")),
        edited(&|state| state["blocked_ips"]["192.0.2.300"] = json!("")),
        edited(&|state| state["blocked_ips"]["2001:db8::1"] = json!("")),
        edited(&|state| state["blocked_ips"]["::ffff:192.0.2.1"] = json!("")),
        edited(&|state| state["name"] = json!("a\u{7}")),
    ] {
        assert!(stage.is_refused(&broken), "{broken}");
    }
    for accepted in [
        edited(&|state| state["blocked_ips"]["2001:db8::"] = json!("")),
        edited(&|state| state["description"] = json!("a\nb")),
    ] {
        assert!(!stage.is_refused(&accepted), "{accepted}");
    }
}

#[test]
fn 大きすぎるファイルは読み込まない() {
    let stage = stage();
    let file = std::fs::File::create(stage.path()).unwrap();
    file.set_len(64 * 1024 * 1024 + 1).unwrap();
    let error = StateFile::at(stage.path()).load().unwrap_err();
    assert!(error.to_string().contains("larger than"), "{error}");
}

#[test]
fn 一覧の件数には上限があり_登録済みの項目は上限でも変更できる() {
    let moderation = Moderation::open(&Config::default(), None).unwrap();
    let ban = |kind: usize| {
        moderation.change(|state| {
            let mut key = [0; 32];
            key[..8].copy_from_slice(&kind.to_be_bytes());
            state
                .pubkeys
                .decide(Decision::Ban, key.into(), kind.to_string())
        })
    };
    moderation
        .change(|state| {
            for i in 0..MAX_ENTRIES_PER_LIST {
                let mut key = [0; 32];
                key[..8].copy_from_slice(&i.to_be_bytes());
                state
                    .pubkeys
                    .decide(Decision::Ban, key.into(), String::new())?;
            }
            Ok::<_, ListIsFull>(())
        })
        .unwrap();
    assert!(matches!(
        ban(MAX_ENTRIES_PER_LIST),
        Err(ChangeError::Refused(ListIsFull))
    ));
    ban(0).unwrap();
    let count = moderation.read(|state| state.pubkeys.banned.len());
    assert_eq!(count, MAX_ENTRIES_PER_LIST);
}

#[test]
fn リレーの名前と説明とアイコンは_変更した項目だけが設定より優先する() {
    let mut stage = stage();
    stage.config.info.name = "configured".to_owned();
    stage.config.info.description = "configured".to_owned();
    let moderation = stage.open();
    let document = || serde_json::from_slice::<Value>(&moderation.information()).unwrap();
    moderation
        .change(|state| {
            state.name = Some("changed".to_owned());
            state.icon = Some("https://relay.example/icon.png".to_owned());
            Ok::<_, ListIsFull>(())
        })
        .unwrap();
    assert_eq!(document()["name"], "changed");
    assert_eq!(document()["description"], "configured");
    assert_eq!(document()["icon"], "https://relay.example/icon.png");
    moderation
        .change(|state| {
            state.name = None;
            Ok::<_, ListIsFull>(())
        })
        .unwrap();
    assert_eq!(document()["name"], "configured");
}

#[test]
fn ip_アドレスの禁止は_ipv6_では_64_ビットの範囲に効く() {
    let moderation = Moderation::open(&Config::default(), None).unwrap();
    let source = |text: &str| Source::from(text.parse::<IpAddr>().unwrap());
    for address in ["192.0.2.1", "2001:db8:0:1::5"] {
        let address = address.parse().unwrap();
        moderation
            .change(|state| state.block_ip(address, String::new()))
            .unwrap();
    }
    for blocked in ["192.0.2.1", "::ffff:192.0.2.1", "2001:db8:0:1:ffff::1"] {
        assert!(moderation.blocks(source(blocked)), "{blocked}");
    }
    for accepted in ["192.0.2.2", "2001:db8:0:2::5"] {
        assert!(!moderation.blocks(source(accepted)), "{accepted}");
    }
    moderation
        .change(|state| {
            state.unblock_ip("2001:db8:0:1::9".parse().unwrap());
            Ok::<_, ListIsFull>(())
        })
        .unwrap();
    assert!(!moderation.blocks(source("2001:db8:0:1::5")));
}

#[test]
fn 同時に変更しても_どの変更も失われない() {
    const THREADS: u8 = 8;
    const CHANGES: u8 = 16;
    let stage = stage();
    let moderation = stage.open();
    std::thread::scope(|scope| {
        for thread in 0..THREADS {
            let moderation = &moderation;
            scope.spawn(move || {
                for i in 0..CHANGES {
                    let mut key = [thread; 32];
                    key[31] = i;
                    moderation
                        .change(|state| {
                            state
                                .pubkeys
                                .decide(Decision::Ban, key.into(), String::new())
                        })
                        .unwrap();
                }
            });
        }
    });
    let expected = usize::from(THREADS) * usize::from(CHANGES);
    for moderation in [&moderation, &stage.open()] {
        let count = moderation.read(|state| state.pubkeys.banned.len());
        assert_eq!(count, expected);
    }
}

proptest! {
    #[test]
    fn どのような内容のファイルでも_panic_しない(
        text in "\\{(\"(version|last_authorized_at|kinds|pubkeys|blocked_ips)\":(1|\\{\\}|\\[\\]|null|\"x\"),?){0,5}\\}|.{0,60}"
    ) {
        let stage = stage();
        std::fs::write(stage.path(), text).unwrap();
        let _ = StateFile::at(stage.path()).load();
    }
}
