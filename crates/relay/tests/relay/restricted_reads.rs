use sabotenic_proto::signing::SigningKey;
use sabotenic_proto::{Event, Filter, HyperLogLog, TagFilter, hex};
use sabotenic_relay::config::Config;
use serde_json::{Value, json};

use crate::auth::{authenticate_as, start};
use crate::common::*;
use crate::metrics::{read_metrics, serve_metrics};
use crate::sync::{expect_refusal, ids_of, open_empty, set_of, synchronize};

const ALICE: u64 = 1;
const BOB: u64 = 2;
const CAROL: u64 = 3;
const ONE_TIME_KEY: u64 = 90;
const AUTH_REQUIRED: &str =
    "auth-required: events of the requested kinds are only served to their authors or recipients";
const RESTRICTED: &str =
    "restricted: events of the requested kinds are only served to their authors or recipients";

fn restrict_everything(config: &mut Config) {
    config.nips.nip04 = true;
    config.nips.nip37 = true;
    config.nips.nip59 = true;
    config.nips.nip78 = true;
}

fn pubkey(seed: u64) -> String {
    hex::encode(&SigningKey::from_seed(seed).pubkey())
}

fn signed(seed: u64, created_at: u64, kind: u16, tags: &[[&str; 2]]) -> Event {
    let tags = tags
        .iter()
        .map(|tag| tag.map(str::to_owned).to_vec())
        .collect();
    SigningKey::from_seed(seed).sign_event(created_at, kind, tags, "x")
}

struct Published {
    note: Event,
    direct_message: Event,
    gift_wrap: Event,
    app_data: Event,
    settings: Event,
    draft: Event,
}

impl Published {
    fn to(relay: &TestRelay) -> Self {
        let bob = pubkey(BOB);
        let to_bob = [["p", &bob[..]]];
        let start = now() - 100;
        let published = Self {
            note: signed(ALICE, start, 1, &to_bob),
            direct_message: signed(ALICE, start + 1, 4, &to_bob),
            gift_wrap: signed(ONE_TIME_KEY, start + 2, 1059, &to_bob),
            app_data: signed(ALICE, start + 3, 78, &to_bob),
            settings: signed(ALICE, start + 4, 30078, &[["d", "settings"]]),
            draft: signed(ALICE, start + 5, 31234, &[["d", "draft"], ["k", "1"]]),
        };
        let mut alice = challenged_client(relay, &[ALICE]);
        for event in published.newest_first().into_iter().rev() {
            alice.publish_accepted(event);
        }
        published
    }

    fn newest_first(&self) -> [&Event; 6] {
        [
            &self.draft,
            &self.settings,
            &self.app_data,
            &self.gift_wrap,
            &self.direct_message,
            &self.note,
        ]
    }

    fn visible_to(&self, person: Option<u64>) -> Vec<&Event> {
        let is_visible = |event: &&Event| match person {
            Some(ALICE) => event.id != self.gift_wrap.id,
            Some(BOB) => [&self.note, &self.direct_message, &self.gift_wrap].contains(event),
            _ => event.id == self.note.id,
        };
        self.newest_first().into_iter().filter(is_visible).collect()
    }
}

fn challenged_client(relay: &TestRelay, people: &[u64]) -> Client {
    let mut client = relay.connect();
    let challenge = client.recv();
    assert_eq!(challenge[0], "AUTH", "{challenge}");
    for person in people {
        authenticate_as(&mut client, *person, challenge[1].as_str().unwrap());
    }
    client
}

fn ids(events: &[&Event]) -> Vec<Value> {
    events.iter().map(|event| json!(hex_id(event))).collect()
}

fn queried(client: &mut Client, filter: &Value) -> Vec<Value> {
    let events = client.query("queried", filter.clone());
    client.send(json!(["CLOSE", "queried"]));
    events.iter().map(|event| event["id"].clone()).collect()
}

fn counted(client: &mut Client, filter: &Value) -> u64 {
    client.send(json!(["COUNT", "counted", filter]));
    let reply = client.recv();
    assert_eq!((&reply[0], &reply[1]), (&json!("COUNT"), &json!("counted")));
    reply[2]["count"].as_u64().unwrap()
}

fn assert_closed(client: &mut Client, label: &str, filters: &[Value], reason: &str) {
    let mut message = vec![json!(label), json!("closed")];
    message.extend_from_slice(filters);
    client.send(Value::Array(message));
    assert_eq!(client.recv(), json!(["CLOSED", "closed", reason]));
}

fn filters_matching_everything(published: &Published) -> Vec<Value> {
    let all = published.newest_first();
    let kinds: Vec<u16> = all.iter().map(|event| event.kind).collect();
    let (oldest, newest) = (published.note.created_at, published.draft.created_at);
    vec![
        json!({}),
        json!({"limit": 6}),
        json!({"ids": ids(&all)}),
        json!({"kinds": kinds}),
        json!({"authors": [pubkey(ALICE), pubkey(ONE_TIME_KEY)]}),
        json!({"authors": [pubkey(ALICE), pubkey(ONE_TIME_KEY)], "kinds": kinds}),
        json!({"since": oldest, "until": newest}),
    ]
}

#[test]
fn 認証していない接続には_どの問い合わせ方でも読めないイベントを渡さない() {
    let relay = start(restrict_everything);
    let published = Published::to(&relay);
    let mut client = challenged_client(&relay, &[]);
    let expected = ids(&published.visible_to(None));
    assert_eq!(expected.len(), 1);
    for filter in filters_matching_everything(&published) {
        assert_eq!(queried(&mut client, &filter), expected, "{filter}");
        assert_eq!(counted(&mut client, &filter), 1, "{filter}");
    }
    for filter in [
        json!({"#p": [pubkey(BOB)]}),
        json!({"#p": [pubkey(BOB)], "limit": 1}),
    ] {
        assert_eq!(queried(&mut client, &filter), expected, "{filter}");
        assert_eq!(counted(&mut client, &filter), 1, "{filter}");
    }
    for filter in [
        json!({"#d": ["settings"]}),
        json!({"#d": ["settings"], "kinds": [1, 30078]}),
        json!({"ids": [hex_id(&published.gift_wrap)]}),
    ] {
        assert!(queried(&mut client, &filter).is_empty(), "{filter}");
        assert_eq!(counted(&mut client, &filter), 0, "{filter}");
    }
}

#[test]
fn 読めない_kind_だけを求める要求は_認証を求めて_closed_で拒否する() {
    let relay = start(restrict_everything);
    Published::to(&relay);
    let mut client = challenged_client(&relay, &[]);
    for kind in [4, 78, 1059, 1234, 21059, 30078, 31234] {
        for label in ["REQ", "COUNT"] {
            let asked = [json!({"kinds": [kind]})];
            assert_closed(&mut client, label, &asked, AUTH_REQUIRED);
            let narrowed = [
                json!({"kinds": [kind, 1059], "#p": [pubkey(BOB)]}),
                json!({"kinds": [kind], "authors": [pubkey(ALICE)], "limit": 0}),
            ];
            assert_closed(&mut client, label, &narrowed, AUTH_REQUIRED);
        }
    }
    client.send(json!(["REQ", "mixed", {"kinds": [1059]}, {"kinds": [1]}]));
    assert_eq!(client.recv()[2]["kind"], 1);
    assert_eq!(client.recv(), json!(["EOSE", "mixed", ["auth", "finish"]]));
}

#[test]
fn 新しく届いた読めないイベントは_購読していても渡さない() {
    let relay = start(restrict_everything);
    let mut anonymous = challenged_client(&relay, &[]);
    assert!(anonymous.query("all", json!({})).is_empty());
    assert!(
        anonymous
            .query("tagged", json!({"#p": [pubkey(BOB)]}))
            .is_empty()
    );
    let bob = pubkey(BOB);
    let to_bob = [["p", &bob[..]]];
    let mut alice = challenged_client(&relay, &[ALICE]);
    for kind in [4, 78, 1059, 1234, 21059, 30078, 31234] {
        alice.publish_accepted(&signed(ALICE, now(), kind, &to_bob));
    }
    anonymous.expect_silence();
    let note = signed(ALICE, now(), 1, &to_bob);
    alice.publish_accepted(&note);
    let mut received = [anonymous.recv(), anonymous.recv()].map(|message| {
        assert_eq!(message[2]["id"], hex_id(&note));
        message[1].as_str().unwrap().to_owned()
    });
    received.sort();
    assert_eq!(received, ["all", "tagged"]);
}

#[test]
fn アプリのデータの投稿には認証を求める() {
    let relay = start(|config| config.nips.nip78 = true);
    let mut client = challenged_client(&relay, &[]);
    for kind in [78, 30078] {
        let event = signed(ALICE, now(), kind, &[]);
        assert_eq!(
            client.publish(&event),
            (
                false,
                "auth-required: this relay only accepts application data from authenticated users"
                    .to_owned()
            )
        );
    }
    client.publish_accepted(&signed(ALICE, now(), 1059, &[]));
}

#[test]
fn フラグが無効な_nip_の_kind_は_誰にでも返す() {
    let relay = start(|config| config.nips.nip59 = true);
    let mut client = challenged_client(&relay, &[]);
    let kinds = [4, 78, 1234, 30078, 31234];
    for (n, kind) in (0..).zip(kinds) {
        client.publish_accepted(&signed(ALICE, now() - n, kind, &[]));
    }
    let filter = json!({"kinds": kinds});
    assert_eq!(queried(&mut client, &filter).len(), kinds.len());
    assert_eq!(counted(&mut client, &filter), kinds.len() as u64);
    let gift_wraps = [json!({"kinds": [1059]})];
    assert_closed(&mut client, "REQ", &gift_wraps, AUTH_REQUIRED);
}

#[test]
fn 認証した接続には_本人が読めるイベントだけを返す() {
    let relay = start(restrict_everything);
    let published = Published::to(&relay);
    for person in [ALICE, BOB, CAROL] {
        let mut client = challenged_client(&relay, &[person]);
        let expected = ids(&published.visible_to(Some(person)));
        for filter in filters_matching_everything(&published) {
            assert_eq!(queried(&mut client, &filter), expected, "{person} {filter}");
            let count = expected.len() as u64;
            assert_eq!(counted(&mut client, &filter), count, "{person} {filter}");
        }
    }
    let mut both = challenged_client(&relay, &[ALICE, BOB]);
    let everything = ids(&published.newest_first());
    assert_eq!(queried(&mut both, &json!({})), everything);
    assert_eq!(counted(&mut both, &json!({})), 6);

    let mut bob = challenged_client(&relay, &[BOB]);
    let own = json!({"kinds": [4, 1059], "#p": [pubkey(BOB)]});
    let expected = ids(&[&published.gift_wrap, &published.direct_message]);
    assert_eq!(queried(&mut bob, &own), expected);
    assert_eq!(counted(&mut bob, &own), 2);
}

#[test]
fn count_の_hll_にも_読めないイベントの公開鍵を含めない() {
    let relay = start(restrict_everything);
    let published = Published::to(&relay);
    let bob = pubkey(BOB);
    let to_bob = Filter {
        tags: vec![TagFilter {
            name: b'p',
            values: vec![bob.clone().into_bytes()],
        }],
        ..Filter::default()
    };
    let mut answers = Vec::new();
    for person in [None, Some(BOB), Some(CAROL)] {
        let mut client = challenged_client(&relay, person.as_slice());
        client.send(json!(["COUNT", "c", {"#p": [bob]}]));
        let visible = published.visible_to(person);
        let mut expected = HyperLogLog::for_filters(std::slice::from_ref(&to_bob)).unwrap();
        for event in &visible {
            expected.add(&event.pubkey);
        }
        let registers = hex::encode(expected.registers());
        let answer = json!({"count": visible.len(), "hll": registers});
        assert_eq!(client.recv(), json!(["COUNT", "c", answer]));
        answers.push(answer);
    }
    assert_ne!(answers[0], answers[1]);
    assert_eq!(answers[0], answers[2]);
}

#[test]
fn 認証済みでも_読めないと確定した要求は_restricted_で拒否し_確定しなければ_0_件で返す() {
    let relay = start(restrict_everything);
    Published::to(&relay);
    let mut carol = challenged_client(&relay, &[CAROL]);
    let by_alice = json!({"kinds": [78, 31234], "authors": [pubkey(ALICE)]});
    for label in ["REQ", "COUNT"] {
        assert_closed(
            &mut carol,
            label,
            std::slice::from_ref(&by_alice),
            RESTRICTED,
        );
    }
    for unreadable in [
        json!({"kinds": [1059], "#p": [pubkey(BOB)]}),
        json!({"kinds": [4], "#p": [pubkey(BOB)], "authors": [pubkey(ALICE)]}),
        json!({"kinds": [30078], "#d": ["settings"]}),
    ] {
        assert!(queried(&mut carol, &unreadable).is_empty(), "{unreadable}");
        assert_eq!(counted(&mut carol, &unreadable), 0, "{unreadable}");
    }
}

#[test]
fn 新しく届いたイベントは_読める人の購読にだけ渡す() {
    let relay = start(restrict_everything);
    let mut clients = [ALICE, BOB, CAROL].map(|person| {
        let mut client = challenged_client(&relay, &[person]);
        assert!(client.query("all", json!({})).is_empty());
        client
    });
    let bob = pubkey(BOB);
    let to_bob = [["p", &bob[..]]];
    let events = [
        signed(ALICE, now(), 4, &to_bob),
        signed(ALICE, now(), 78, &to_bob),
        signed(ONE_TIME_KEY, now(), 1059, &to_bob),
        signed(ONE_TIME_KEY, now(), 21059, &to_bob),
        signed(ALICE, now(), 1, &to_bob),
    ];
    let mut publisher = challenged_client(&relay, &[CAROL]);
    for event in &events {
        publisher.publish_accepted(event);
    }
    let received = [&[4, 78, 1][..], &[4, 1059, 21059, 1], &[1]];
    for (client, kinds) in clients.iter_mut().zip(received) {
        let mut seen: Vec<u64> = kinds
            .iter()
            .map(|_| client.recv()[2]["kind"].as_u64().unwrap())
            .collect();
        let mut expected: Vec<u64> = kinds.to_vec();
        seen.sort_unstable();
        expected.sort_unstable();
        assert_eq!(seen, expected);
        client.expect_silence();
    }
}

#[test]
fn 購読したあとに認証しても_新着には認証の結果を使う() {
    let relay = start(restrict_everything);
    let mut client = relay.connect();
    let challenge = client.recv();
    assert!(client.query("all", json!({})).is_empty());
    let bob = pubkey(BOB);
    let gift_wrap = |created_at| signed(ONE_TIME_KEY, created_at, 1059, &[["p", &bob]]);
    let mut publisher = challenged_client(&relay, &[]);
    publisher.publish_accepted(&gift_wrap(now() - 1));
    client.expect_silence();
    authenticate_as(&mut client, BOB, challenge[1].as_str().unwrap());
    let after = gift_wrap(now());
    publisher.publish_accepted(&after);
    assert_eq!(client.recv()[2]["id"], hex_id(&after));
}

fn hints_after_stored_events(client: &mut Client, filters: &[Value]) -> Vec<String> {
    let mut request = vec![json!("REQ"), json!("hinted")];
    request.extend_from_slice(filters);
    client.send(Value::Array(request));
    let eose = loop {
        let message = client.recv();
        if message[0] != "EVENT" {
            break message;
        }
    };
    assert_eq!((&eose[0], &eose[1]), (&json!("EOSE"), &json!("hinted")));
    client.send(json!(["CLOSE", "hinted"]));
    let hints = eose.get(2).and_then(Value::as_array);
    let hints = hints.into_iter().flatten();
    hints
        .map(|hint| hint.as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn 読めないイベントに一致し得る購読の_eose_には_有無によらず_auth_を付ける() {
    let relay = start(restrict_everything);
    let [alice, bob] = [ALICE, BOB].map(pubkey);
    let mut anonymous = challenged_client(&relay, &[]);
    let mut recipient = challenged_client(&relay, &[BOB]);
    let mut check = |case: &str| {
        for (filters, for_anonymous, for_bob) in [
            (vec![json!({"kinds": [1]})], false, false),
            (vec![json!({"kinds": [1], "#p": [bob]})], false, false),
            (vec![json!({"kinds": [1], "limit": 1})], false, false),
            (vec![json!({})], true, true),
            (vec![json!({"authors": [alice]})], true, true),
            (vec![json!({"#p": [bob], "kinds": [1, 1059]})], true, false),
            (vec![json!({"#p": [alice], "kinds": [1, 1059]})], true, true),
            (vec![json!({"authors": [bob]})], true, false),
            (
                vec![json!({"kinds": [1]}), json!({"kinds": [1059]})],
                true,
                true,
            ),
            (
                vec![json!({"kinds": [1]}), json!({"limit": 0})],
                false,
                false,
            ),
        ] {
            let has_auth = |client: &mut Client| {
                hints_after_stored_events(client, &filters).contains(&"auth".to_owned())
            };
            assert_eq!(
                has_auth(&mut anonymous),
                for_anonymous,
                "{case} {filters:?}"
            );
            assert_eq!(has_auth(&mut recipient), for_bob, "{case} {filters:?}");
        }
    };
    check("保存前");
    Published::to(&relay);
    check("保存後");
}

#[test]
fn auth_のヒントは_残りの有無のヒントと併記する() {
    let relay = start(restrict_everything);
    let start = now() - 100;
    let mut client = challenged_client(&relay, &[]);
    for n in 0..2 {
        client.publish_accepted(&signed(ALICE, start + n, 1, &[]));
    }
    let notes = json!({"kinds": [1, 1059]});
    let newest = json!({"kinds": [1, 1059], "limit": 1});
    let hints = hints_after_stored_events(&mut client, &[notes]);
    assert_eq!(hints, ["auth", "finish"]);
    let hints = hints_after_stored_events(&mut client, &[newest]);
    assert_eq!(hints, ["auth"]);
}

#[test]
fn 検索にも_対象の_kind_に読めないものがあり得れば_auth_を付ける() {
    for (kinds, expected) in [(vec![1, 1059], vec!["auth"]), (vec![1], vec![])] {
        let relay = start(|config| {
            config.nips.nip59 = true;
            config.nips.nip50 = true;
            config.search.memory_mib = 1;
            config.search.kinds = kinds;
        });
        let mut client = challenged_client(&relay, &[]);
        for text in ["猫", ""] {
            let search = [json!({"search": text})];
            assert_eq!(hints_after_stored_events(&mut client, &search), expected);
        }
    }
}

#[test]
fn 検索で確認する候補の上限に_読めないイベントを数えない() {
    let relay = start(|config| {
        config.nips.nip78 = true;
        config.nips.nip50 = true;
        config.search.memory_mib = 1;
        config.search.kinds = vec![1, 30078];
        config.search.max_candidates = 3;
    });
    let start = now() - 100;
    let mut alice = challenged_client(&relay, &[ALICE]);
    let notes = [0, 1, 2].map(|n| signed(ALICE, start + n, 1, &[]));
    let settings = [3, 4, 5, 6].map(|n| signed(ALICE, start + n, 30078, &[["d", "settings"]]));
    for event in notes.iter().chain(&settings) {
        alice.publish_accepted(event);
    }
    let search = json!({"search": "x"});
    let [oldest, middle, newest] = &notes;
    let of_alice = ids(&[&settings[3], newest, middle]);
    wait_until("最後の投稿が検索で見つかる", || {
        queried(&mut alice, &search) == of_alice
    });
    let mut anonymous = challenged_client(&relay, &[]);
    let expected = ids(&[newest, middle, oldest]);
    assert_eq!(queried(&mut anonymous, &search), expected);
}

#[test]
fn 読めないイベントが再送されたら_署名が正しい場合だけ重複と答える() {
    let relay = start(restrict_everything);
    let published = Published::to(&relay);
    let with_wrong_signature = |event: &Event| {
        let mut event = event.clone();
        event.sig[63] ^= 1;
        event
    };
    let duplicate = (true, "duplicate: already have this event".to_owned());
    let unknown = signed(ALICE, now() - 50, 30078, &[["d", "unknown"]]);
    let mut carol = challenged_client(&relay, &[CAROL]);
    let refused = carol.publish(&with_wrong_signature(&unknown));
    assert!(
        !refused.0 && refused.1.starts_with("invalid: "),
        "{refused:?}"
    );
    for event in published.newest_first() {
        let is_readable = event.id == published.note.id;
        let expected = if is_readable { &duplicate } else { &refused };
        let answer = carol.publish(&with_wrong_signature(event));
        assert_eq!(&answer, expected, "kind {}", event.kind);
        assert_eq!(carol.publish(event), duplicate, "kind {}", event.kind);
    }
}

#[test]
fn ヒントか閲覧の制限が無効なら_auth_を付けない() {
    let without_hints = start(|config| {
        restrict_everything(config);
        config.nips.nip67 = false;
    });
    let without_restrictions = start(|_| {});
    for (relay, expected) in [
        (without_hints, vec![]),
        (without_restrictions, vec!["finish"]),
    ] {
        let mut client = challenged_client(&relay, &[]);
        let hints = hints_after_stored_events(&mut client, &[json!({})]);
        assert_eq!(hints, expected);
    }
}

#[test]
fn 同期の集合に読めないイベントを含めず_読めないイベントだけの同期は拒否する() {
    let relay = start(|config| {
        restrict_everything(config);
        config.nips.nip77 = true;
    });
    let published = Published::to(&relay);
    for person in [None, Some(ALICE), Some(BOB), Some(CAROL)] {
        let people: Vec<u64> = person.into_iter().collect();
        let mut client = challenged_client(&relay, &people);
        let found = synchronize(&mut client, "s", &json!({}), &set_of([]), 60_000);
        assert_eq!(
            found.need,
            ids_of(published.visible_to(person)),
            "{person:?}"
        );
    }
    let mut anonymous = challenged_client(&relay, &[]);
    open_empty(&mut anonymous, "s", &json!({"kinds": [1059]}));
    expect_refusal(&mut anonymous, "s", AUTH_REQUIRED);
    let mut carol = challenged_client(&relay, &[CAROL]);
    let of_alice = json!({"kinds": [78], "authors": [pubkey(ALICE)]});
    open_empty(&mut carol, "s", &of_alice);
    expect_refusal(&mut carol, "s", RESTRICTED);
}

#[test]
fn 閲覧の制限で拒否した要求を_理由を分けて計測値に数え_送らない新着は配信に数えない() {
    let relay = start(|config| {
        restrict_everything(config);
        serve_metrics(config);
        config.nips.nip77 = true;
    });
    let mut anonymous = challenged_client(&relay, &[]);
    assert!(anonymous.query("all", json!({})).is_empty());
    let hidden = json!({"kinds": [1059]});
    for label in ["REQ", "COUNT"] {
        assert_closed(
            &mut anonymous,
            label,
            std::slice::from_ref(&hidden),
            AUTH_REQUIRED,
        );
    }
    open_empty(&mut anonymous, "s", &hidden);
    expect_refusal(&mut anonymous, "s", "auth-required: ");
    let mut alice = challenged_client(&relay, &[ALICE]);
    alice.publish_accepted(&signed(ALICE, now(), 1059, &[]));
    let note = signed(ALICE, now(), 1, &[]);
    alice.publish_accepted(&note);
    assert_eq!(anonymous.recv()[2]["id"], hex_id(&note));

    let page = read_metrics(&relay);
    let closed = "sabotenic_requests_closed_total";
    assert_eq!(page.labeled(closed, "restricted_reading"), 2.0);
    assert_eq!(page.sum(closed), 2.0);
    let refused = "sabotenic_syncs_refused_total";
    assert_eq!(page.labeled(refused, "restricted_reading"), 1.0);
    assert_eq!(page.sum(refused), 1.0);
    assert_eq!(page.value("sabotenic_event_deliveries_total"), 1.0);
}
