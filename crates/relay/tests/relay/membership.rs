use std::collections::BTreeSet;
use std::sync::mpsc;

use sabotenic_proto::signing::SigningKey;
use sabotenic_proto::{Event, EventLimits, hex};
use sabotenic_relay::config::Config;
use serde_json::{Value, json};
use tungstenite::Message;

use crate::auth::authenticated_as;
use crate::common::*;
use crate::management::{Admin, TRUE, send, with_management};
use crate::metrics::{page_where, read_metrics, serve_metrics};

const CODE: &str = "a secret invite code";
const LIST: u16 = 13534;
const ROLE: u16 = 33534;
const ADDED: u16 = 8000;
const REMOVED: u16 = 8001;
const JOIN: u16 = 28934;
const LEAVE: u16 = 28936;
const ALICE: u64 = 1;
const BOB: u64 = 2;
const WELCOME: &str = "info: welcome to this relay";
const WRONG_CODE: &str = "restricted: that is an invalid invite code";

fn with_membership(config: &mut Config) {
    with_management(config);
    config.nips.nip42 = true;
    config.nips.nip43 = true;
    let key = config.storage.path.with_file_name("relay.key");
    std::fs::write(&key, "0b".repeat(32)).unwrap();
    config.server.secret_key_file = key;
}

fn start(adjust: impl FnOnce(&mut Config)) -> (TestRelay, Admin) {
    let relay = TestRelay::start(|config| {
        with_membership(config);
        adjust(config);
    });
    (relay, Admin::new())
}

fn signed(seed: u64, created_at: u64, kind: u16, tags: &[&[&str]]) -> Event {
    let tags = tags
        .iter()
        .map(|tag| tag.iter().map(|value| (*value).to_owned()).collect())
        .collect();
    SigningKey::from_seed(seed).sign_event(created_at, kind, tags, "")
}

fn join(seed: u64, code: &str) -> Event {
    signed(seed, now(), JOIN, &[&["-"], &["claim", code]])
}

fn leave(seed: u64) -> Event {
    signed(seed, now(), LEAVE, &[&["-"]])
}

fn accepted(message: &str) -> (bool, String) {
    (true, message.to_owned())
}

fn refused(message: &str) -> (bool, String) {
    (false, message.to_owned())
}

fn pubkey(seed: u64) -> String {
    hex::encode(&SigningKey::from_seed(seed).pubkey())
}

fn watcher(relay: &TestRelay, kinds: &[u16]) -> Client {
    let mut client = relay.connect();
    assert_eq!(client.recv()[0], "AUTH");
    client.query("live", json!({"kinds": kinds, "limit": 0}));
    client
}

fn from_relay(relay: &TestRelay, event: &Value) -> (u64, Value) {
    let signed = Event::from_json_str(&event.to_string(), &EventLimits::default()).unwrap();
    signed.verify(&mut Vec::new()).unwrap();
    assert_eq!(event["pubkey"], relay.information()["self"], "{event}");
    assert_eq!(event["tags"][0], json!(["-"]), "{event}");
    let mut tags = event["tags"].as_array().unwrap().clone();
    tags.remove(0);
    (event["kind"].as_u64().unwrap(), tags.into())
}

fn stored(relay: &TestRelay, kind: u16) -> Vec<Value> {
    let mut client = relay.connect();
    assert_eq!(client.recv()[0], "AUTH");
    client.query("s", json!({"kinds": [kind]}))
}

fn members(relay: &TestRelay) -> Value {
    match stored(relay, LIST).as_slice() {
        [] => Value::Null,
        [list] => from_relay(relay, list).1,
        lists => panic!("メンバー一覧は 1 つのはず: {lists:?}"),
    }
}

fn wait_for_members(relay: &TestRelay, expected: &Value) {
    wait_until(
        &format!("メンバー一覧が {expected} になる"),
        || members(relay) == *expected,
    );
}

pub fn stop_in_time(mut relay: TestRelay, situation: &str) -> TestRelay {
    let (done, stopped) = mpsc::channel();
    std::thread::spawn(move || {
        relay.stop();
        let _ = done.send(relay);
    });
    stopped
        .recv_timeout(PATIENCE)
        .unwrap_or_else(|_| panic!("停止が時間内に終わらない: {situation}"))
}

fn edit_state(relay: &TestRelay, edit: impl FnOnce(&mut Value)) {
    let path = relay.folder().join("management.json");
    let mut state = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    edit(&mut state);
    std::fs::write(&path, state.to_string()).unwrap();
}

#[test]
fn 招待コードで参加し_離脱すると_一覧と増減のイベントをリレーの鍵で発行する() {
    let (mut relay, mut admin) = start(|_| {});
    assert!(
        relay.information()["supported_nips"]
            .as_array()
            .unwrap()
            .contains(&json!(43))
    );
    wait_for_members(&relay, &json!([]));
    assert_eq!(admin.call(&relay, "createclaim", &json!([CODE])), TRUE);
    let mut watcher = watcher(&relay, &[LIST, ADDED, REMOVED]);
    let mut both = |list: Value, kind: u16| {
        let received: BTreeSet<_> = (0..2)
            .map(|_| from_relay(&relay, &watcher.recv()[2]))
            .map(|(kind, tags)| (kind, tags.to_string()))
            .collect();
        let change = json!([["p", pubkey(ALICE)]]);
        let expected = [
            (u64::from(LIST), list.to_string()),
            (u64::from(kind), change.to_string()),
        ];
        assert_eq!(received, BTreeSet::from(expected));
    };

    let mut alice = authenticated_as(&relay, ALICE);
    assert_eq!(alice.publish(&join(ALICE, CODE)), accepted(WELCOME));
    both(json!([["member", pubkey(ALICE)]]), ADDED);
    assert_eq!(
        alice.publish(&join(ALICE, "another wrong code")),
        accepted("duplicate: you are already a member of this relay")
    );
    assert_eq!(
        alice.publish(&leave(ALICE)),
        accepted("info: you are no longer a member of this relay")
    );
    both(json!([]), REMOVED);
    assert_eq!(
        alice.publish(&leave(ALICE)),
        accepted("duplicate: you are not a member of this relay")
    );
    assert_eq!(alice.publish(&join(ALICE, CODE)), accepted(WELCOME));
    both(json!([["member", pubkey(ALICE)]]), ADDED);

    let list = stored(&relay, LIST);
    relay.restart();
    assert_eq!(stored(&relay, LIST), list);
    assert_eq!(stored(&relay, ADDED).len(), 2);
    let listed = admin.call(&relay, "listallowedpubkeys", &json!([]));
    assert_eq!(listed[0]["pubkey"], pubkey(ALICE));
}

#[test]
fn 続けて参加しても_最後の一覧に全員が載る() {
    const PEOPLE: u64 = 10;
    let (relay, mut admin) = start(|_| {});
    admin.call(&relay, "createclaim", &json!([CODE]));
    for seed in 1..=PEOPLE {
        let mut client = authenticated_as(&relay, seed);
        assert_eq!(client.publish(&join(seed, CODE)), accepted(WELCOME));
    }
    let mut everyone: Vec<_> = (1..=PEOPLE).map(pubkey).collect();
    everyone.sort();
    let everyone: Vec<_> = everyone.iter().map(|key| json!(["member", key])).collect();
    wait_for_members(&relay, &everyone.into());
}

#[test]
fn 参加した人だけが投稿できる設定と組み合わせられ_kind_の制限は申請とリレーの発行に効かない() {
    let (relay, mut admin) = start(|config| {
        config.management.only_allowed_pubkeys_can_write = true;
        config.limits.allowed_kinds = vec![1];
        config.limits.max_event_tags = 2;
    });
    admin.call(&relay, "createclaim", &json!([CODE]));
    let mut alice = authenticated_as(&relay, ALICE);
    let refusal = "restricted: only allowed public keys can write to this relay";
    let first = note(ALICE, now(), "first");
    assert_eq!(alice.publish(&first), refused(refusal));
    assert_eq!(alice.publish(&join(ALICE, CODE)), accepted(WELCOME));
    alice.publish_accepted(&first);
    wait_for_members(&relay, &json!([["member", pubkey(ALICE)]]));
    assert!(alice.publish(&leave(ALICE)).0);
    let second = note(ALICE, now(), "second");
    assert_eq!(alice.publish(&second), refused(refusal));
}

#[test]
fn 条件を満たさない申請は_理由を付けて断る() {
    let (relay, mut admin) = start(|_| {});
    admin.call(&relay, "createclaim", &json!([CODE]));
    let mut stranger = relay.connect();
    assert_eq!(stranger.recv()[0], "AUTH");
    let denied = "only the public key itself can ask to join or leave";
    for request in [join(ALICE, CODE), leave(ALICE)] {
        let refusal = refused(&format!("auth-required: {denied}"));
        assert_eq!(stranger.publish(&request), refusal);
    }
    let mut alice = authenticated_as(&relay, ALICE);
    for request in [join(BOB, CODE), leave(BOB)] {
        let refusal = refused(&format!("restricted: {denied}"));
        assert_eq!(alice.publish(&request), refusal);
    }
    assert_eq!(
        alice.publish(&join(ALICE, "a wrong invite code")),
        refused(WRONG_CODE)
    );
    let claim: &[&str] = &["claim", CODE];
    for (request, expected) in [
        (
            signed(ALICE, now() - 3600, JOIN, &[&["-"], claim]),
            "invalid: event creation date is too far off",
        ),
        (
            signed(ALICE, now() + 3600, LEAVE, &[&["-"]]),
            "invalid: event creation date is too far off",
        ),
        (
            signed(ALICE, now(), JOIN, &[&["-"]]),
            "invalid: a request to join must have a `claim` tag",
        ),
        (
            signed(ALICE, now(), LEAVE, &[]),
            "invalid: a request to leave must have a `-` tag",
        ),
        (
            Event {
                content: "changed".to_owned(),
                ..join(ALICE, CODE)
            },
            "invalid: ",
        ),
        (
            Event {
                sig: leave(ALICE).sig,
                ..join(ALICE, CODE)
            },
            "invalid: ",
        ),
    ] {
        let (is_accepted, message) = alice.publish(&request);
        assert!(!is_accepted, "{message}");
        assert!(message.starts_with(expected), "{message}");
    }
    let allowed = admin.call(&relay, "listallowedpubkeys", &json!([]));
    assert_eq!(allowed, json!([]));
    let without_protection = signed(ALICE, now(), JOIN, &[claim]);
    assert_eq!(alice.publish(&without_protection), accepted(WELCOME));
}

#[test]
fn 誤った招待コードを続けると_正しいコードでも断る() {
    let (relay, mut admin) = start(|_| {});
    admin.call(&relay, "createclaim", &json!([CODE]));
    let mut alice = authenticated_as(&relay, ALICE);
    for attempt in 0..10 {
        let wrong = join(ALICE, &format!("wrong code {attempt}"));
        assert_eq!(alice.publish(&wrong), refused(WRONG_CODE));
    }
    let request = join(ALICE, CODE);
    alice.send_text(event_message(&request));
    let ok = alice.recv();
    let expected = "rate-limited: too many invalid invite codes";
    assert_eq!((&ok[2], &ok[3]), (&json!(false), &json!(expected)));
    let wait: u64 = ok[4].as_str().unwrap().parse().unwrap();
    assert!((1..=600_000).contains(&wait), "{wait}");
    let allowed = admin.call(&relay, "listallowedpubkeys", &json!([]));
    assert_eq!(allowed, json!([]));
}

#[test]
fn 参加の成功が続いた接続元からの参加は_待ち時間を付けて断る() {
    let (relay, mut admin) = start(|_| {});
    admin.call(&relay, "createclaim", &json!([CODE]));
    for seed in 1..=10 {
        let mut client = authenticated_as(&relay, seed);
        assert_eq!(client.publish(&join(seed, CODE)), accepted(WELCOME));
    }
    let mut late = authenticated_as(&relay, 11);
    late.send_text(event_message(&join(11, CODE)));
    let ok = late.recv();
    let expected = "rate-limited: too many people joined from your address";
    assert_eq!((&ok[2], &ok[3]), (&json!(false), &json!(expected)));
    let wait: u64 = ok[4].as_str().unwrap().parse().unwrap();
    assert!((1..=600_000).contains(&wait), "{wait}");
    let allowed = admin.call(&relay, "listallowedpubkeys", &json!([]));
    assert_eq!(allowed.as_array().unwrap().len(), 10);
}

#[test]
fn 参加と離脱の記録も_接続元の書き込みコストに数え_成功しなかった申請の分は戻す() {
    let (relay, mut admin) = start(|config| {
        config.limits.write_cost_per_sec_per_ip = 1;
        config.limits.write_cost_burst_per_ip = 1;
    });
    admin.call(&relay, "createclaim", &json!([CODE]));
    let mut alice = authenticated_as(&relay, ALICE);
    for _ in 0..2 {
        let wrong = join(ALICE, "a wrong invite code");
        assert_eq!(alice.publish(&wrong), refused(WRONG_CODE));
    }
    assert_eq!(alice.publish(&join(ALICE, CODE)), accepted(WELCOME));
    let (is_accepted, message) = alice.publish(&leave(ALICE));
    let expected = "rate-limited: too much data written from your address";
    assert!(!is_accepted && message.starts_with(expected), "{message}");
}

#[test]
fn 申請は保存も配信もせず_招待コードをログに残さない() {
    let (mut relay, mut admin) = start(|config| {
        config.access_log.enabled = true;
        config.access_log.dir = config.storage.path.with_file_name("log");
    });
    let mut watcher = watcher(&relay, &[JOIN, LEAVE]);
    assert_eq!(admin.call(&relay, "createclaim", &json!([CODE])), TRUE);
    let listed = admin.call(&relay, "listclaims", &json!([]));
    assert_eq!(listed, json!([CODE]));
    let mut alice = authenticated_as(&relay, ALICE);
    for request in [
        join(ALICE, "wrong invite code"),
        join(ALICE, CODE),
        leave(ALICE),
    ] {
        alice.publish(&request);
    }
    watcher.expect_silence();
    assert!(stored(&relay, JOIN).is_empty());
    assert_eq!(admin.call(&relay, "deleteclaim", &json!([CODE])), TRUE);
    assert_eq!(alice.publish(&join(ALICE, CODE)), refused(WRONG_CODE));
    relay.stop();

    let folder = std::fs::read_dir(relay.folder().join("log")).unwrap();
    let log: String = folder
        .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
        .collect();
    assert!(!log.contains("invite code\""), "{log}");
    let results: Vec<_> = log
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|line| line["e"] == "event")
        .map(|line| format!("{} {}", line["result"], line["reason"]).replace('"', ""))
        .collect();
    assert_eq!(
        results,
        [
            "refused wrong_claim",
            "joined null",
            "left null",
            "refused wrong_claim"
        ]
    );
}

#[test]
fn 申請の結果を_理由ごとに_1_件ずつ計測値に数え_処理が終われば枠を返す() {
    let (relay, mut admin) = start(serve_metrics);
    admin.call(&relay, "createclaim", &json!([CODE]));
    let mut alice = authenticated_as(&relay, ALICE);
    for (request, is_accepted) in [
        (join(ALICE, CODE), true),
        (join(ALICE, CODE), true),
        (leave(ALICE), true),
        (leave(ALICE), true),
        (join(ALICE, "another secret code"), false),
        (join(BOB, CODE), false),
        (signed(ALICE, now(), LEAVE, &[]), false),
        (signed(ALICE, now(), LIST, &[]), false),
    ] {
        assert_eq!(alice.publish(&request).0, is_accepted);
    }
    let page = read_metrics(&relay);
    let events = |result| page.labeled("sabotenic_events_total", result);
    assert_eq!(events("joined"), 1.0);
    assert_eq!(events("left"), 1.0);
    assert_eq!(events("duplicate"), 2.0);
    assert_eq!(events("refused"), 4.0);
    assert_eq!(page.sum("sabotenic_events_total"), 8.0);
    let refused = |reason| page.labeled("sabotenic_events_refused_total", reason);
    assert_eq!(refused("wrong_claim"), 1.0);
    assert_eq!(refused("membership_auth_required"), 1.0);
    assert_eq!(refused("membership_not_protected"), 1.0);
    assert_eq!(refused("only_from_the_relay"), 1.0);
    assert_eq!(page.sum("sabotenic_events_refused_total"), 4.0);
    assert_eq!(page.value("sabotenic_event_ok_seconds_count"), 5.0);
    page_where(&relay, "申請が使った枠が戻る", |page| {
        page.labeled("sabotenic_memory_bytes", "write_queue") == 0.0
    });
}

#[test]
fn リレーだけが発行できる種類は_有効なときだけ利用者から受け付けない() {
    let refusal = "blocked: only the relay itself can publish events of this kind";
    let kinds = [LIST, ROLE, ADDED, REMOVED, 28935];
    let (relay, _) = start(|_| {});
    let mut client = relay.connect();
    assert_eq!(client.recv()[0], "AUTH");
    for kind in kinds {
        let event = signed(ALICE, now(), kind, &[&["d", "a"]]);
        assert_eq!(client.publish(&event), refused(refusal), "{kind}");
    }
    let relay = TestRelay::start(|_| {});
    let mut client = relay.connect();
    for kind in kinds {
        client.publish_accepted(&signed(ALICE, now(), kind, &[&["d", "a"]]));
    }
}

#[test]
fn ロールの作成と割り当てと削除が_定義と一覧に反映され_禁止すると一覧から外れる() {
    let (mut relay, mut admin) = start(|_| {});
    let king = json!(["28b7e50f", "king", "ruler of the relay", 37, 1]);
    assert_eq!(admin.call(&relay, "createrole", &king), TRUE);
    let definition = |label: &str| {
        json!([
            ["d", "28b7e50f"],
            ["label", label],
            ["description", "ruler of the relay"],
            ["color", "37"],
            ["order", "1"]
        ])
    };
    let definitions = |relay: &TestRelay| -> Vec<Value> {
        let events = stored(relay, ROLE);
        events
            .iter()
            .map(|event| from_relay(relay, event).1)
            .collect()
    };
    wait_until("ロールの定義が保存される", || {
        definitions(&relay) == [definition("king")]
    });
    assert_eq!(
        admin.call(&relay, "allowpubkey", &json!([pubkey(ALICE)])),
        TRUE
    );
    let assignment = json!([pubkey(ALICE), "28b7e50f"]);
    assert_eq!(admin.call(&relay, "assignrole", &assignment), TRUE);
    wait_for_members(&relay, &json!([["member", pubkey(ALICE), "28b7e50f"]]));

    let queen = json!(["28b7e50f", "queen", "ruler of the relay", "37", "1"]);
    assert_eq!(admin.call(&relay, "editrole", &queen), TRUE);
    wait_until("ロールの定義が置き換わる", || {
        definitions(&relay) == [definition("queen")]
    });
    assert_eq!(admin.call(&relay, "deleterole", &json!(["28b7e50f"])), TRUE);
    wait_until("ロールの定義が消える", || {
        definitions(&relay).is_empty()
    });
    wait_for_members(&relay, &json!([["member", pubkey(ALICE)]]));
    assert_eq!(admin.call(&relay, "createrole", &king), TRUE);
    relay.restart();
    assert_eq!(definitions(&relay), [definition("king")]);

    assert_eq!(
        admin.call(&relay, "banpubkey", &json!([pubkey(ALICE)])),
        TRUE
    );
    wait_for_members(&relay, &json!([]));
    admin.call(&relay, "createclaim", &json!([CODE]));
    let mut alice = authenticated_as(&relay, ALICE);
    assert_eq!(
        alice.publish(&join(ALICE, CODE)),
        refused("restricted: this public key is banned from this relay")
    );
}

#[test]
fn 止まっている間に変わった状態を_起動時の一覧とロールの定義に反映する() {
    let (mut relay, mut admin) = start(|_| {});
    admin.call(&relay, "createrole", &json!(["old"]));
    admin.call(&relay, "allowpubkey", &json!([pubkey(ALICE)]));
    wait_for_members(&relay, &json!([["member", pubkey(ALICE)]]));
    relay.stop();
    edit_state(&relay, |state| {
        state["membership"]["roles"] = json!({"new": {
            "label": "new", "description": null, "color": null, "order": null
        }});
        state["pubkeys"]["allowed"] = json!({pubkey(BOB): "edited"});
    });
    relay.restart();
    wait_for_members(&relay, &json!([["member", pubkey(BOB)]]));
    wait_until("ロールの定義が状態と一致する", || {
        let roles = stored(&relay, ROLE);
        roles.len() == 1 && roles[0]["tags"][1] == json!(["d", "new"])
    });
}

#[test]
fn 上限の人数の一覧でも_続けて保存と配信ができ_読み続ける購読者の接続は切れない() {
    const MOST: usize = 10_000;
    let (mut relay, mut admin) = start(|config| config.storage.map_size_mib = 64);
    admin.call(&relay, "createclaim", &json!([CODE]));
    relay.stop();
    edit_state(&relay, |state| {
        let members = (1..MOST).map(|n| (format!("{n:064x}"), json!("")));
        state["pubkeys"]["allowed"] = Value::Object(members.collect());
    });
    relay.restart();
    let count = |list: &Value| list["tags"].as_array().unwrap().len() - 1;
    let is_stored = |expected: usize| {
        let lists = stored(&relay, LIST);
        lists.iter().map(count).eq([expected])
    };
    wait_until("起動時の一覧が保存される", || {
        is_stored(MOST - 1)
    });
    let mut watcher = watcher(&relay, &[LIST]);
    let mut alice = authenticated_as(&relay, ALICE);
    for (request, expected) in [
        (join(ALICE, CODE), MOST),
        (leave(ALICE), MOST - 1),
        (join(ALICE, CODE), MOST),
    ] {
        assert!(alice.publish(&request).0);
        let list = watcher.recv()[2].clone();
        assert_eq!(count(&list), expected);
        assert!(list.to_string().len() > 700_000);
    }
    assert!(is_stored(MOST));
    let mut bob = authenticated_as(&relay, BOB);
    assert_eq!(
        bob.publish(&join(BOB, CODE)),
        refused("error: the member list of this relay is full")
    );
}

#[test]
fn 申請の処理中に停止しても時間内に終わり_応答した内容は一覧の発行まで済んでいる() {
    const PEOPLE: u64 = 5;
    let (mut relay, mut admin) = start(|_| {});
    admin.call(&relay, "createclaim", &json!([CODE]));
    let mut clients: Vec<_> = (1..=PEOPLE)
        .map(|seed| (seed, authenticated_as(&relay, seed)))
        .collect();
    for (seed, client) in &mut clients {
        for request in [join(*seed, CODE), leave(*seed), join(*seed, CODE)] {
            client.send_text(event_message(&request));
        }
    }
    let mut joined = BTreeSet::new();
    let mut note_answer = |seed: u64, ok: &Value| {
        assert_eq!((&ok[0], &ok[2]), (&json!("OK"), &json!(true)), "{ok}");
        match ok[3] == WELCOME {
            true => joined.insert(pubkey(seed)),
            false => joined.remove(&pubkey(seed)),
        };
    };
    let (first, client) = &mut clients[0];
    note_answer(*first, &client.recv());
    let (done, stopped) = mpsc::channel();
    std::thread::spawn(move || {
        relay.stop();
        let _ = done.send(relay);
    });
    for (seed, client) in &mut clients {
        loop {
            match client.socket.read() {
                Ok(Message::Text(text)) => {
                    note_answer(*seed, &serde_json::from_str(&text).unwrap());
                }
                Ok(Message::Close(_)) => break,
                Ok(_) => {}
                Err(error) => panic!("close のフレームが届くはず: {error}"),
            }
        }
    }
    drop(clients);
    let mut relay = stopped.recv_timeout(PATIENCE).unwrap();
    relay.adjust(|config| config.nips.nip43 = false);
    relay.restart();
    let expected: Vec<_> = joined.iter().map(|key| json!(["member", key])).collect();
    assert_eq!(members(&relay), Value::from(expected));
}

#[test]
fn メンバーを禁止すると_一覧から外れて投稿も消え_リレー自身の公開鍵は禁止できない() {
    let (mut relay, mut admin) = start(|_| {});
    for member in [ALICE, BOB] {
        let member = json!([pubkey(member)]);
        assert_eq!(admin.call(&relay, "allowpubkey", &member), TRUE);
    }
    let both = {
        let mut keys = [pubkey(ALICE), pubkey(BOB)];
        keys.sort_unstable();
        json!([["member", keys[0]], ["member", keys[1]]])
    };
    wait_for_members(&relay, &both);
    let mut client = relay.connect();
    assert_eq!(client.recv()[0], "AUTH");
    for author in [ALICE, BOB] {
        client.publish_accepted(&signed(author, now(), 1, &[]));
    }
    let authors_of_notes = |relay: &TestRelay| {
        let notes = stored(relay, 1);
        notes
            .iter()
            .map(|note| note["pubkey"].clone())
            .collect::<Vec<_>>()
    };

    let own_key = json!([relay.information()["self"]]);
    let refused = admin.request("banpubkey", &own_key);
    let response = send(&relay, &refused);
    assert!(
        response.contains("the one of this relay itself"),
        "{response}"
    );
    assert_eq!(members(&relay), both);
    assert_eq!(authors_of_notes(&relay).len(), 2);

    let alice = json!([pubkey(ALICE)]);
    assert_eq!(admin.call(&relay, "banpubkey", &alice), TRUE);
    assert_eq!(authors_of_notes(&relay), [json!(pubkey(BOB))]);
    wait_for_members(&relay, &json!([["member", pubkey(BOB)]]));
    wait_until("メンバーから外したことを発行する", || {
        stored(&relay, REMOVED).len() == 1
    });
    drop(client);
    relay.restart();
    assert_eq!(members(&relay), json!([["member", pubkey(BOB)]]));
    assert_eq!(authors_of_notes(&relay), [json!(pubkey(BOB))]);
}

#[test]
fn リレーが署名したイベントは禁止できず_保存していない_id_と利用者のイベントは禁止できる() {
    let (mut relay, mut admin) = start(|_| {});
    let role = json!(["28b7e50f", "king"]);
    assert_eq!(admin.call(&relay, "createrole", &role), TRUE);
    let alice = json!([pubkey(ALICE)]);
    assert_eq!(admin.call(&relay, "allowpubkey", &alice), TRUE);
    let list = json!([["member", pubkey(ALICE)]]);
    wait_for_members(&relay, &list);
    let published = |relay: &TestRelay| [LIST, ROLE, ADDED].map(|kind| stored(relay, kind));
    wait_until("ロールの定義と増減が保存される", || {
        published(&relay).iter().all(|events| events.len() == 1)
    });
    let before = published(&relay);
    for event in before.iter().flatten() {
        let request = admin.request("banevent", &json!([event["id"]]));
        let response = send(&relay, &request);
        let expected = "this event is signed by the key of this relay itself";
        assert!(response.contains(expected), "{response}");
    }
    let banned = admin.call(&relay, "listbannedevents", &json!([]));
    assert_eq!(banned, json!([]));
    assert_eq!(published(&relay), before);

    let note = signed(BOB, now(), 1, &[]);
    let mut client = relay.connect();
    assert_eq!(client.recv()[0], "AUTH");
    client.publish_accepted(&note);
    for id in [hex::encode(&note.id), "0a".repeat(32)] {
        assert_eq!(admin.call(&relay, "banevent", &json!([id])), TRUE);
    }
    assert!(stored(&relay, 1).is_empty());
    drop(client);
    relay.restart();
    assert_eq!(published(&relay), before);
}

#[test]
fn リレーの鍵を設定していても_機能の組み合わせによらず_停止は時間内に終わる() {
    for (nip43, nip86) in [(false, false), (false, true), (true, false), (true, true)] {
        let (relay, mut admin) = start(|config| {
            config.nips.nip43 = nip43;
            config.nips.nip86 = nip86;
        });
        let mut client = relay.connect();
        assert_eq!(client.recv()[0], "AUTH");
        client.publish_accepted(&signed(ALICE, now(), 1, &[]));
        if nip86 {
            for (method, member) in [("allowpubkey", BOB), ("banpubkey", ALICE)] {
                let member = json!([pubkey(member)]);
                assert_eq!(admin.call(&relay, method, &member), TRUE);
            }
        }
        drop(client);
        stop_in_time(relay, &format!("nip43 = {nip43}, nip86 = {nip86}"));
    }
}

#[test]
fn 停止の直前に変えたメンバーの一覧は_発行と保存を終えてから止まる() {
    let (relay, mut admin) = start(|_| {});
    for (method, member) in [
        ("allowpubkey", ALICE),
        ("allowpubkey", BOB),
        ("banpubkey", ALICE),
    ] {
        let member = json!([pubkey(member)]);
        assert_eq!(admin.call(&relay, method, &member), TRUE);
    }
    let mut relay = stop_in_time(relay, "変更の直後");
    relay.adjust(|config| config.nips.nip43 = false);
    relay.restart();
    assert_eq!(members(&relay), json!([["member", pubkey(BOB)]]));
    let removed = stored(&relay, REMOVED);
    assert_eq!(removed.len(), 1);
    let of_alice = json!([["p", pubkey(ALICE)]]);
    assert_eq!(from_relay(&relay, &removed[0]).1, of_alice);
}
