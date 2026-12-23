use std::net::IpAddr;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE};
use proptest::prelude::*;
use sabotenic_proto::signing::SigningKey;
use sabotenic_proto::{Event, hex};
use sabotenic_ws::parse_request;
use sha2::{Digest as _, Sha256};

use super::failures::FAILURES_PER_SOURCE;
use super::*;
use crate::flow::WriterTask;
use crate::moderation::{Decision, Identity, State};
use crate::publisher::{Draft, Publisher};
use crate::test_support::{TemporaryDir, lines_logged_by, temporary_dir, temporary_store};

const NOW: u64 = 1_798_000_000;
const ADMIN: u64 = 1;
const STRANGER: u64 = 2;
const RELAY: u64 = 9;
const URL: &str = "wss://relay.example/";
const LIST: &[u8] = br#"{"method":"listbannedpubkeys","params":[]}"#;
const TRUE: Value = Value::Bool(true);

struct Stage {
    config: Config,
    management: Management,
    eraser: Eraser,
    ordered: Ordered,
    store: Store,
    _dir: TemporaryDir,
    _store_dir: TemporaryDir,
}

type Ordered = Arc<Mutex<Vec<Banned>>>;

impl Stage {
    fn new() -> Self {
        Self::adjusted(|_| {})
    }

    fn with_membership() -> Self {
        Self::adjusted(|config| {
            config.nips.nip42 = true;
            config.nips.nip43 = true;
            let key = config.management.state_file.with_file_name("relay.key");
            config.server.secret_key_file = key;
        })
    }

    fn with_membership_and_publisher() -> (Self, Receiver<Draft>) {
        let mut stage = Self::with_membership();
        let (publisher, recorded) = Publisher::recording();
        let identity = Identity {
            pubkey: SigningKey::from_seed(RELAY).pubkey(),
            publisher,
        };
        let moderation = Moderation::open(&stage.config, Some(identity)).unwrap();
        stage.management = Management::new(&stage.config, Arc::new(moderation)).unwrap();
        (stage, recorded)
    }

    fn adjusted(adjust: impl FnOnce(&mut Config)) -> Self {
        let dir = temporary_dir();
        let mut config = Config::default();
        config.nips.nip86 = true;
        config.server.public_url = Some("wss://relay.example".to_owned().try_into().unwrap());
        config.management.admins = vec![SigningKey::from_seed(ADMIN).pubkey()];
        config.management.state_file = dir.path().join("management.json");
        adjust(&mut config);
        config.validate().unwrap();
        let (writer, ordered) = writer_reporting(Some(true));
        let (store, store_dir) = temporary_store(8 << 20);
        Self {
            management: open(&config),
            config,
            eraser: Eraser::new(writer),
            ordered,
            store,
            _dir: dir,
            _store_dir: store_dir,
        }
    }

    fn restart(&mut self) {
        self.management = open(&self.config);
    }

    fn accept(&self, signed: &Signed) -> Result<IncomingCall, CallRefusal> {
        self.accept_head(&signed.head(&signed.authorization()), NOW)
    }

    fn accept_head(&self, head: &str, now: u64) -> Result<IncomingCall, CallRefusal> {
        let request = parse_request(head.as_bytes(), 1 << 20).unwrap().unwrap();
        self.management.accept(&request, caller(), now)
    }

    fn call_at(&self, created_at: u64, method: &str, params: &Value) -> Outcome {
        let mut signed = Signed::for_body(
            json!({"method": method, "params": params})
                .to_string()
                .as_bytes(),
        );
        signed.created_at = created_at;
        self.answer(&self.accept(&signed).unwrap(), &signed.body)
    }

    fn answer(&self, call: &IncomingCall, body: &[u8]) -> Outcome {
        self.management
            .answer(call, body, caller(), NOW, &self.eraser, &self.store)
    }

    fn take_ordered(&self) -> Vec<Banned> {
        std::mem::take(&mut *self.ordered.lock().unwrap())
    }
}

fn writer_reporting(has_erased: Option<bool>) -> (Sender<WriterTask>, Ordered) {
    let (writer, tasks) = channel();
    let ordered = Ordered::default();
    std::thread::spawn({
        let ordered = Arc::clone(&ordered);
        move || {
            let mut unanswered = Vec::new();
            for task in tasks {
                let WriterTask::Erase(order) = task else {
                    panic!("消去の依頼が届くはず: {task:?}");
                };
                ordered.lock().unwrap().push(order.banned);
                match has_erased {
                    Some(has_erased) => order.report(has_erased),
                    None => unanswered.push(order),
                }
            }
        }
    });
    (writer, ordered)
}

fn open(config: &Config) -> Management {
    Management::new(config, Arc::new(Moderation::open(config, None).unwrap())).unwrap()
}

fn caller() -> Source {
    IpAddr::from([192, 0, 2, 9]).into()
}

fn tag(name: &str, value: &str) -> Vec<String> {
    vec![name.to_owned(), value.to_owned()]
}

fn digest(body: &[u8]) -> String {
    hex::encode(Sha256::digest(body).as_slice())
}

struct Signed {
    seed: u64,
    kind: u16,
    created_at: u64,
    tags: Vec<Vec<String>>,
    body: Vec<u8>,
    request_line: &'static str,
}

impl Signed {
    fn for_body(body: &[u8]) -> Self {
        Self {
            seed: ADMIN,
            kind: 27235,
            created_at: NOW,
            tags: vec![
                tag("u", URL),
                tag("method", "POST"),
                tag("payload", &digest(body)),
            ],
            body: body.to_vec(),
            request_line: "POST / HTTP/1.1",
        }
    }

    fn event(&self) -> Event {
        SigningKey::from_seed(self.seed).sign_event(
            self.created_at,
            self.kind,
            self.tags.clone(),
            "",
        )
    }

    fn authorization(&self) -> String {
        authorization_of(&self.event())
    }

    fn head(&self, authorization: &str) -> String {
        format!(
            "{}\r\nHost: attacker.example\r\nContent-Type: application/nostr+json+rpc\r\n\
             Content-Length: {}\r\n{authorization}\r\n",
            self.request_line,
            self.body.len()
        )
    }
}

fn json_of(event: &Event) -> Vec<u8> {
    let mut json = Vec::new();
    event.write_json(&mut json);
    json
}

fn authorization_of(event: &Event) -> String {
    format!(
        "Authorization: Nostr {}\r\n",
        STANDARD.encode(json_of(event))
    )
}

fn fill_until_refused(mut add: impl FnMut(Key) -> bool) {
    let added = (0_u64..).take_while(|n| {
        let mut key = [0; 32];
        key[..8].copy_from_slice(&n.to_be_bytes());
        add(key.into())
    });
    assert!(added.count() > 0);
}

fn kinds_published(recorded: &Receiver<Draft>) -> Vec<u16> {
    let mut kinds: Vec<_> = recorded.try_iter().map(|draft| draft.kind).collect();
    kinds.sort_unstable();
    kinds
}

fn reason_of(refusals: impl FnOnce()) -> String {
    let lines = lines_logged_by(refusals);
    assert_eq!(lines.len(), 1, "{lines:?}");
    lines.into_iter().next().unwrap()
}

#[test]
fn 正しく認証した要求を受け付ける() {
    let stage = Stage::new();
    let signed = Signed::for_body(LIST);
    let call = stage.accept(&signed).unwrap();
    assert_eq!(call.body_len, LIST.len());
    let outcome = stage.answer(&call, LIST);
    let json = br#"{"result":[]}"#.to_vec();
    assert_eq!(outcome, Outcome::new(200, ManagementResult::Answered, json));
}

#[test]
fn 認証は_条件を_1_つでも満たさなければ失敗する() {
    type Break = fn(&mut Signed);
    let cases: [(&str, Break); 24] = [
        ("not of kind", |signed| signed.kind = 27234),
        ("too far", |signed| signed.created_at = NOW - 61),
        ("too far", |signed| signed.created_at = NOW + 61),
        ("too far", |signed| signed.created_at = 0),
        ("`u` tag", |signed| drop(signed.tags.remove(0))),
        ("`u` tag", |signed| signed.tags.push(tag("u", URL))),
        ("`u` tag", |signed| signed.tags[0] = vec!["u".to_owned()]),
        ("`u` tag", |signed| signed.tags[0].push(String::new())),
        ("`u` tag", |signed| {
            signed.tags[0] = tag("u", "wss://attacker.example/");
        }),
        ("`u` tag", |signed| {
            signed.tags[0] = tag("u", "http://relay.example/");
        }),
        ("`u` tag", |signed| {
            signed.tags[0] = tag("u", "wss://relay.example/?");
        }),
        ("`u` tag", |signed| {
            signed.tags[0] = tag("u", "wss://RELAY.example/");
        }),
        ("`u` tag", |signed| {
            signed.request_line = "POST /?a=1 HTTP/1.1";
        }),
        ("`u` tag", |signed| {
            signed.request_line = "POST http://attacker.example/ HTTP/1.1";
        }),
        ("`method` tag", |signed| drop(signed.tags.remove(1))),
        ("`method` tag", |signed| {
            signed.tags[1] = tag("method", "GET")
        }),
        ("`method` tag", |signed| {
            signed.tags[1] = tag("method", "post");
        }),
        ("`method` tag", |signed| {
            signed.tags.push(tag("method", "GET"));
        }),
        ("`payload` tag", |signed| drop(signed.tags.remove(2))),
        ("`payload` tag", |signed| {
            signed.tags[2] = tag("payload", "");
        }),
        ("`payload` tag", |signed| {
            signed.tags[2][1].make_ascii_uppercase();
        }),
        ("`payload` tag", |signed| {
            let another = signed.tags[2].clone();
            signed.tags.push(another);
        }),
        ("not in management.admins", |signed| signed.seed = STRANGER),
        ("valid event", |signed| {
            signed.tags.extend(vec![tag("t", "x"); 20]);
        }),
    ];
    for (i, (reason, break_it)) in cases.into_iter().enumerate() {
        let stage = Stage::new();
        let mut signed = Signed::for_body(LIST);
        break_it(&mut signed);
        let line = reason_of(|| {
            assert_eq!(stage.accept(&signed), Err(CallRefusal::Unauthorized), "{i}");
        });
        assert!(line.contains(reason), "{i}: {line}");
        assert!(line.contains("source=192.0.2.9"), "{line}");
    }
}

#[test]
fn 認証イベントの_id_と署名を検証する() {
    let stage = Stage::new();
    let signed = Signed::for_body(LIST);
    let mut wrong_id = signed.event();
    wrong_id.id[0] ^= 1;
    let mut wrong_signature = signed.event();
    wrong_signature.sig[0] ^= 1;
    let mut changed = signed.event();
    changed.created_at -= 1;
    let mut stolen = Signed {
        seed: STRANGER,
        ..Signed::for_body(LIST)
    }
    .event();
    stolen.pubkey = signed.event().pubkey;
    let mut stolen_with_right_id = stolen.clone();
    stolen_with_right_id.id = signed.event().id;
    for (event, reason) in [
        (wrong_id, "wrong ID"),
        (wrong_signature, "wrong signature"),
        (changed, "wrong ID"),
        (stolen, "wrong ID"),
        (stolen_with_right_id, "wrong signature"),
    ] {
        let stage = Stage::new();
        let head = signed.head(&authorization_of(&event));
        let line = reason_of(|| {
            let result = stage.accept_head(&head, NOW);
            assert_eq!(result, Err(CallRefusal::Unauthorized));
        });
        assert!(line.contains(reason), "{line}");
    }
    assert!(stage.accept(&signed).is_ok());
}

#[test]
fn authorization_ヘッダーは_1_つだけの_nostr_方式を受け付ける() {
    let signed = Signed::for_body(LIST);
    let json = json_of(&signed.event());
    let (padded, unpadded) = (STANDARD.encode(&json), STANDARD_NO_PAD.encode(&json));
    for accepted in [
        format!("Authorization: Nostr {padded}\r\n"),
        format!("Authorization: Nostr {unpadded}\r\n"),
        format!("authorization: nostr  {padded}\r\n"),
    ] {
        let result = Stage::new().accept_head(&signed.head(&accepted), NOW);
        assert!(result.is_ok(), "{accepted}");
    }
    let with_url_safe_letters = URL_SAFE.encode(br#"{"a":"???>>>"}"#);
    for (refused, reason) in [
        (String::new(), "no Authorization"),
        (
            format!("Authorization: Nostr {padded}\r\nAuthorization: Nostr {padded}\r\n"),
            "more than one",
        ),
        (format!("Authorization: Bearer {padded}\r\n"), "not `Nostr"),
        (format!("Authorization: {padded}\r\n"), "not `Nostr"),
        ("Authorization: Nostr\r\n".to_owned(), "not `Nostr"),
        ("Authorization: Nostr \r\n".to_owned(), "not `Nostr"),
        (format!("Authorization: Nostr {padded}!\r\n"), "valid event"),
        (
            format!("Authorization: Nostr {padded},{padded}\r\n"),
            "valid event",
        ),
        ("Authorization: Nostr e30=\r\n".to_owned(), "valid event"),
        (
            format!("Authorization: Nostr {with_url_safe_letters}\r\n"),
            "valid event",
        ),
        (
            format!("Proxy-Authorization: Nostr {padded}\r\n"),
            "no Authorization",
        ),
    ] {
        let stage = Stage::new();
        let line = reason_of(|| {
            let result = stage.accept_head(&signed.head(&refused), NOW);
            assert_eq!(result, Err(CallRefusal::Unauthorized), "{refused}");
        });
        assert!(line.contains(reason), "{refused}: {line}");
    }
}

#[test]
fn 公開_url_から作った_4_つの表記を受け付ける() {
    for url in [
        "wss://relay.example",
        "wss://relay.example/",
        "https://relay.example",
        "https://relay.example/",
    ] {
        let mut signed = Signed::for_body(LIST);
        signed.tags[0] = tag("u", url);
        assert!(Stage::new().accept(&signed).is_ok(), "{url}");
    }
}

#[test]
fn 時刻の許容範囲は前後_60_秒とする() {
    for created_at in [NOW - 60, NOW + 60] {
        let mut signed = Signed::for_body(LIST);
        signed.created_at = created_at;
        assert!(Stage::new().accept(&signed).is_ok(), "{created_at}");
    }
}

#[test]
fn 署名した本文と違う本文を拒否する() {
    let stage = Stage::new();
    let signed = Signed::for_body(LIST);
    let call = stage.accept(&signed).unwrap();
    let mut changed = LIST.to_vec();
    changed[12] ^= 1;
    for body in [&changed[..], &LIST[1..], b""] {
        let outcome = stage.answer(&call, body);
        assert_eq!(outcome.status, 401);
        assert_eq!(outcome.json, br#"{"error":"unauthorized","result":null}"#);
    }
    let outcome = stage.answer(&call, LIST);
    assert_eq!(outcome.status, 200);
}

#[test]
fn 同じ認証イベントは_1_回しか使えない() {
    let stage = Stage::new();
    let signed = Signed::for_body(LIST);
    let (first, second) = (stage.accept(&signed), stage.accept(&signed));
    let answer = |call: Result<IncomingCall, CallRefusal>| {
        let outcome = stage.answer(&call.unwrap(), LIST);
        outcome.status
    };
    assert_eq!(answer(first), 200);
    assert_eq!(answer(second), 401);
    assert_eq!(answer(stage.accept(&signed)), 401);
}

#[test]
fn 変更に使った認証イベントは再起動しても使えない() {
    let mut stage = Stage::new();
    let ban = json!([hex::encode(&[7; 32])]);
    assert_eq!(stage.call_at(NOW, "banpubkey", &ban).status, 200);
    assert_eq!(stage.call_at(NOW - 5, "unbanpubkey", &ban).status, 200);
    stage.restart();
    assert_eq!(stage.call_at(NOW - 5, "unbanpubkey", &ban).status, 401);
    assert_eq!(stage.call_at(NOW, "banpubkey", &ban).status, 401);
    assert_eq!(stage.call_at(NOW + 1, "unbanpubkey", &ban).status, 200);
}

#[test]
fn 招待コードの一覧の取得に使った認証イベントは_再起動しても使えない() {
    let mut stage = Stage::with_membership();
    let none = json!([]);
    assert_eq!(
        stage.call_at(NOW - 1, "listbannedpubkeys", &none).status,
        200
    );
    stage.restart();
    assert_eq!(
        stage.call_at(NOW - 1, "listbannedpubkeys", &none).status,
        200
    );
    assert_eq!(stage.call_at(NOW, "listclaims", &none).status, 200);
    stage.restart();
    assert_eq!(stage.call_at(NOW, "listclaims", &none).status, 401);
    assert_eq!(stage.call_at(NOW + 1, "listclaims", &none).status, 200);
}

#[test]
fn 拒否した変更に使った認証イベントも再起動しても使えない() {
    let mut stage = Stage::new();
    let own_address = json!([caller().address().unwrap().to_string()]);
    let refused = stage.call_at(NOW, "blockip", &own_address);
    assert_eq!(refused.change.unwrap().result, ChangeResult::Refused);
    stage.restart();
    assert_eq!(stage.call_at(NOW, "blockip", &own_address).status, 401);
    let listed = stage.call_at(NOW + 1, "listblockedips", &json!([]));
    assert_eq!(result_of(&listed), json!([]));
}

#[test]
fn 許可の一覧が上限に達して拒否した変更は_禁止の一覧も変えない() {
    let mut stage = Stage::new();
    let target = json!([hex::encode(&SigningKey::from_seed(STRANGER).pubkey())]);
    let banned = json!([{"pubkey": target[0]}]);
    assert_eq!(stage.call_at(NOW, "banpubkey", &target).status, 200);
    let fill = |state: &mut State| {
        let pubkeys = &mut state.pubkeys;
        fill_until_refused(|key| pubkeys.decide(Decision::Allow, key, String::new()).is_ok());
        Ok::<_, Infallible>(())
    };
    stage.management.moderation.change(fill).unwrap();
    let refused = stage.call_at(NOW + 1, "allowpubkey", &target);
    assert_eq!(refused.change.unwrap().result, ChangeResult::Refused);
    let listed = |created_at, stage: &Stage| {
        result_of(&stage.call_at(created_at, "listbannedpubkeys", &json!([])))
    };
    assert_eq!(listed(NOW + 2, &stage), banned);
    stage.restart();
    assert_eq!(listed(NOW + 3, &stage), banned);
}

#[test]
fn 署名の検証に失敗し続けた接続元は_待ち時間を付けて断り_ほかの接続元は受け付ける() {
    let stage = Stage::new();
    let valid = Signed::for_body(LIST);
    let mut by_stranger = Signed::for_body(LIST);
    by_stranger.seed = STRANGER;
    let head = by_stranger.head(&by_stranger.authorization());
    for _ in 0..FAILURES_PER_SOURCE {
        let refused = stage.accept_head(&head, NOW);
        assert_eq!(refused, Err(CallRefusal::Unauthorized));
    }
    let refused = stage.accept_head(&head, NOW).unwrap_err();
    assert_eq!(refused.status(), 429);
    assert!((1..=60).contains(&refused.retry_after_secs().unwrap()));
    assert_eq!(stage.accept(&valid).unwrap_err().status(), 429);
    let head = valid.head(&valid.authorization());
    let request = parse_request(head.as_bytes(), 1 << 20).unwrap().unwrap();
    let elsewhere = IpAddr::from([192, 0, 2, 10]).into();
    assert!(stage.management.accept(&request, elsewhere, NOW).is_ok());
}

#[test]
fn 計算を伴わない認証の失敗は_回数に数えない() {
    let stage = Stage::new();
    let mut outdated = Signed::for_body(LIST);
    outdated.created_at = NOW - 61;
    for authorization in [String::new(), outdated.authorization()] {
        for _ in 0..=FAILURES_PER_SOURCE {
            let refused = stage.accept_head(&outdated.head(&authorization), NOW);
            assert_eq!(refused, Err(CallRefusal::Unauthorized));
        }
    }
    assert!(stage.accept(&Signed::for_body(LIST)).is_ok());
}

#[test]
fn 本文が一致しない要求と_使用済みの認証イベントも_失敗として数える() {
    for body in [LIST, b"{}"] {
        let stage = Stage::new();
        let signed = Signed::for_body(LIST);
        let head = signed.head(&signed.authorization());
        let uses_before_failing = u32::from(body == LIST);
        for _ in 0..FAILURES_PER_SOURCE + uses_before_failing {
            let call = stage.accept_head(&head, NOW).unwrap();
            stage.answer(&call, body);
        }
        let refused = stage.accept_head(&head, NOW).unwrap_err();
        assert_eq!(refused.status(), 429);
    }
}

#[test]
fn 使った認証イベントを忘れるときは_それより古いものをすべて拒否する() {
    let authorization = |created_at: u64, id: u8| {
        let mut signed = Signed::for_body(LIST);
        signed.created_at = created_at;
        let mut authorization = Stage::new()
            .accept_head(&signed.head(&signed.authorization()), created_at)
            .unwrap()
            .authorization;
        authorization.id = [id; 32].into();
        authorization
    };
    let old = authorization(NOW, 1);
    let mut used = UsedAuthorizations::refusing_until(0);
    assert!(used.use_once(&old, NOW));
    assert!(!used.use_once(&old, NOW + 60));
    assert!(used.use_once(&authorization(NOW + 61, 2), NOW + 61));
    assert!(!used.use_once(&old, NOW));
    assert!(!used.use_once(&authorization(NOW, 3), NOW));

    let mut used = UsedAuthorizations::refusing_until(0);
    let base = authorization(NOW, 1);
    for i in 0..2000_u32 {
        let mut one = base;
        let mut id = [0; 32];
        id[..4].copy_from_slice(&i.to_be_bytes());
        one.id = id.into();
        one.created_at = NOW - 60 + u64::from(i / 20);
        assert!(used.use_once(&one, NOW), "{i}");
        assert!(!used.use_once(&one, NOW), "{i}");
    }
    let mut first = base;
    first.id = [0; 32].into();
    first.created_at = NOW - 60;
    assert!(!used.use_once(&first, NOW));
}

fn result_of(outcome: &Outcome) -> Value {
    assert_eq!(outcome.status, 200);
    let reply: Value = serde_json::from_slice(&outcome.json).unwrap();
    assert!(reply.get("error").is_none(), "{reply}");
    reply["result"].clone()
}

fn error_of(outcome: &Outcome) -> String {
    let reply: Value = serde_json::from_slice(&outcome.json).unwrap();
    assert_eq!(reply["result"], Value::Null);
    reply["error"].as_str().unwrap().to_owned()
}

struct Sequence {
    stage: Stage,
    next: std::cell::Cell<u64>,
}

impl Sequence {
    fn new(stage: Stage) -> Self {
        Self {
            stage,
            next: (NOW - 60).into(),
        }
    }

    fn call(&self, method: &str, params: &Value) -> Outcome {
        let created_at = self.next.get();
        self.next.set(created_at + 1);
        self.stage.call_at(created_at, method, params)
    }

    fn result(&self, method: &str, params: &Value) -> Value {
        result_of(&self.call(method, params))
    }
}

fn supported(api: &Sequence) -> Vec<String> {
    serde_json::from_value(api.result("supportedmethods", &json!([]))).unwrap()
}

#[test]
fn 対応する一覧には_実際に呼べるほかのメソッドがすべて載る() {
    let api = Sequence::new(Stage::new());
    let with_membership = Sequence::new(Stage::with_membership());
    for (api, count) in [(&api, 22), (&with_membership, 30)] {
        let names = supported(api);
        assert_eq!(names.len(), count);
        assert!(!names.contains(&"supportedmethods".to_owned()));
        for name in names {
            let too_many = json!([1, 2, 3, 4, 5, 6]);
            let error = error_of(&api.call(&name, &too_many));
            assert_eq!(error, "wrong number of parameters", "{name}");
        }
    }
    for name in [
        "createrole",
        "listclaims",
        "listeventsneedingmoderation",
        "",
    ] {
        let error = error_of(&api.call(name, &json!([])));
        assert_eq!(error, "this method is not supported", "{name}");
    }
}

#[test]
fn 公開鍵とイベントの禁止と許可は_互いの一覧から取り除く() {
    for (noun, list, field) in [("pubkey", "pubkeys", "pubkey"), ("event", "events", "id")] {
        let api = Sequence::new(Stage::new());
        let key = "0a".repeat(32);
        let banned = || api.result(&format!("listbanned{list}"), &json!([]));
        let allowed = || api.result(&format!("listallowed{list}"), &json!([]));
        let done = |verb: &str, params: Value| {
            let outcome = api.call(&format!("{verb}{noun}"), &params);
            assert_eq!(result_of(&outcome), true);
        };
        done("ban", json!([key, "spam"]));
        assert_eq!(banned(), json!([{field: key, "reason": "spam"}]));
        done("allow", json!([key]));
        assert_eq!((banned(), allowed()), (json!([]), json!([{field: key}])));
        done("ban", json!([key, null]));
        assert_eq!((banned(), allowed()), (json!([{field: key}]), json!([])));
        done("unban", json!([key, "reason"]));
        assert_eq!((banned(), allowed()), (json!([]), json!([])));
        done("allow", json!([key, ""]));
        done("unallow", json!([key]));
        assert_eq!((banned(), allowed()), (json!([]), json!([])));
    }
}

#[test]
fn kind_の一覧は_設定と変更を合わせた結果を返す() {
    let mut stage = Stage::new();
    stage.config.limits.allowed_kinds = vec![7, 1];
    stage.restart();
    let api = Sequence::new(stage);
    let lists = || {
        let allowed = api.result("listallowedkinds", &json!([]));
        (allowed, api.result("listdisallowedkinds", &json!([])))
    };
    assert_eq!(lists(), (json!([1, 7]), json!([])));
    assert_eq!(api.result("allowkind", &json!([30023])), true);
    assert_eq!(api.result("disallowkind", &json!([7])), true);
    assert_eq!(lists(), (json!([1, 30023]), json!([7])));
    assert_eq!(api.result("allowkind", &json!([7])), true);
    assert_eq!(lists(), (json!([1, 7, 30023]), json!([])));
}

#[test]
fn 自分の接続元の_ip_アドレスは禁止できない() {
    let api = Sequence::new(Stage::new());
    let outcome = api.call("blockip", &json!(["::ffff:192.0.2.9"]));
    assert_eq!(error_of(&outcome), BLOCKS_THE_CALLER);
    assert!(!outcome.has_blocked_a_source);
    assert_eq!(api.result("listblockedips", &json!([])), json!([]));

    let outcome = api.call("blockip", &json!(["2001:db8:0:1::5", "abuse"]));
    assert!(outcome.has_blocked_a_source);
    assert_eq!(
        api.result("listblockedips", &json!([])),
        json!([{"ip": "2001:db8:0:1::", "reason": "abuse"}])
    );
    assert_eq!(api.result("unblockip", &json!(["2001:db8:0:1::"])), true);
    assert_eq!(api.result("listblockedips", &json!([])), json!([]));
}

#[test]
fn 不正な引数はエラーにして_何も変更しない() {
    let api = Sequence::new(Stage::new());
    let before = api.stage.management.moderation.read(Clone::clone);
    let long = "x".repeat(100_000 / 2);
    for (method, params) in [
        ("banpubkey", json!([])),
        ("banpubkey", json!(["0A".repeat(32)])),
        ("banpubkey", json!(["0a".repeat(31)])),
        ("banpubkey", json!([7])),
        ("banpubkey", json!(["0a".repeat(32), 7])),
        ("banpubkey", json!(["0a".repeat(32), "a\nb"])),
        ("banpubkey", json!(["0a".repeat(32), "x".repeat(513)])),
        ("banevent", json!([null])),
        ("allowkind", json!([65536])),
        ("allowkind", json!([-1])),
        ("allowkind", json!([1.5])),
        ("allowkind", json!(["1"])),
        ("allowkind", json!([1, "reason"])),
        ("blockip", json!(["192.0.2.0/24"])),
        ("blockip", json!(["relay.example"])),
        ("blockip", json!(["fe80::1%eth0"])),
        ("changerelayname", json!([null])),
        ("changerelayname", json!(["a\nb"])),
        ("changerelayname", json!([long])),
        ("changerelaydescription", json!([long])),
        ("changerelaydescription", json!(["a\u{0}b"])),
        ("changerelayicon", json!(["javascript:alert(1)"])),
        ("listbannedpubkeys", json!([1])),
        ("supportedmethods", json!([1])),
    ] {
        let outcome = api.call(method, &params);
        assert_eq!(outcome.status, 200, "{method}");
        assert!(!error_of(&outcome).is_empty(), "{method}");
        assert_eq!(outcome.change, None);
    }
    assert_eq!(api.stage.management.moderation.read(Clone::clone), before);
}

#[test]
fn ロールを作成し_メンバーに割り当て_消すと割り当ても消える() {
    let api = Sequence::new(Stage::with_membership());
    let member = "0a".repeat(32);
    let state = || api.stage.management.moderation.read(Clone::clone);
    assert_eq!(api.result("createrole", &json!(["a"])), json!(true));
    let full = json!(["b", "label", "description", "360", -1]);
    assert_eq!(api.result("createrole", &full), json!(true));
    let error = error_of(&api.call("createrole", &json!(["a", "again"])));
    assert_eq!(error, "there is already a role with this id");
    let error = error_of(&api.call("editrole", &json!(["c"])));
    assert_eq!(error, "there is no role with this id");
    let error = error_of(&api.call("assignrole", &json!([member, "a"])));
    assert!(error.contains("is not a member"), "{error}");

    api.result("allowpubkey", &json!([member]));
    for id in ["a", "b"] {
        assert_eq!(api.result("assignrole", &json!([member, id])), json!(true));
    }
    assert_eq!(
        api.result("unassignrole", &json!([member, "a"])),
        json!(true)
    );
    let edited = json!(["b", "changed", null, "", null]);
    assert_eq!(api.result("editrole", &edited), json!(true));
    let membership = serde_json::to_value(state().membership).unwrap();
    assert_eq!(membership["assigned"], json!({&member: ["b"]}));
    let role = json!({"label": "changed", "description": null, "color": null, "order": null});
    assert_eq!(membership["roles"]["b"], role);
    assert_eq!(api.result("deleterole", &json!(["b"])), json!(true));
    assert!(state().membership.assigned.is_empty());
    assert_eq!(state().membership.roles.len(), 1);
}

#[test]
fn 拒否した変更と保存できない変更では_メンバーの一覧を発行しない() {
    let (stage, recorded) = Stage::with_membership_and_publisher();
    let state_file = stage.config.management.state_file.clone();
    let api = Sequence::new(stage);
    let published = || kinds_published(&recorded);
    let member = "0a".repeat(32);
    api.result("allowpubkey", &json!([member]));
    assert_eq!(published(), [8000, 13534]);
    api.result("createrole", &json!(["a"]));
    assert_eq!(published(), [33534]);

    let own_address = json!([caller().address().unwrap().to_string()]);
    for (method, params) in [
        ("createrole", json!(["a", "again"])),
        ("editrole", json!(["missing"])),
        ("assignrole", json!([member, "missing"])),
        ("assignrole", json!(["0b".repeat(32), "a"])),
        ("blockip", own_address),
    ] {
        let refused = api.call(method, &params);
        assert_eq!(refused.change.unwrap().result, ChangeResult::Refused);
        assert_eq!(published(), [0_u16; 0], "{method}");
    }

    std::fs::remove_dir_all(state_file.parent().unwrap()).unwrap();
    let not_saved = api.call("unallowpubkey", &json!([member]));
    assert_eq!(not_saved.change.unwrap().result, ChangeResult::NotSaved);
    assert_eq!(published(), [0_u16; 0]);
}

#[test]
fn 招待コードの一覧を返し_変更の記録には値を残さない() {
    let api = Sequence::new(Stage::with_membership());
    let code = "a secret invite code";
    let lines = lines_logged_by(|| {
        for method in ["createclaim", "deleteclaim"] {
            let outcome = api.call(method, &json!([code]));
            assert_eq!(result_of(&outcome), json!(true));
            assert_eq!(outcome.change.unwrap().target, "(invite code)");
            let expected = if method == "createclaim" {
                json!([code])
            } else {
                json!([])
            };
            assert_eq!(api.result("listclaims", &json!([])), expected);
        }
        api.call("createclaim", &json!(["bad code\n"]));
    });
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(!lines.concat().contains(code), "{lines:?}");
}

#[test]
fn ロールと招待コードの不正な引数はエラーにして_最後に使った時刻のほかは何も変更しない() {
    let api = Sequence::new(Stage::with_membership());
    let member = "0a".repeat(32);
    api.result("allowpubkey", &json!([member]));
    let state = || {
        let mut state = api.stage.management.moderation.read(Clone::clone);
        state.last_authorized_at = 0;
        state
    };
    let before = state();
    for (method, params) in [
        ("createrole", json!([])),
        ("createrole", json!([""])),
        ("createrole", json!([1])),
        ("createrole", json!(["a\nb"])),
        ("createrole", json!(["x".repeat(65)])),
        ("createrole", json!(["a", 1])),
        ("createrole", json!(["a", "x".repeat(257)])),
        ("createrole", json!(["a", "a", "x".repeat(1025)])),
        ("createrole", json!(["a", "a", "a", 361])),
        ("createrole", json!(["a", "a", "a", -1])),
        ("createrole", json!(["a", "a", "a", "red"])),
        ("createrole", json!(["a", "a", "a", 1.5])),
        ("createrole", json!(["a", "a", "a", 1, "9".repeat(20)])),
        ("assignrole", json!([member])),
        ("assignrole", json!([member, "missing"])),
        ("assignrole", json!(["0a", "missing"])),
        ("createclaim", json!([])),
        ("createclaim", json!([12_345_678])),
        ("createclaim", json!(["7 bytes"])),
        ("createclaim", json!(["x".repeat(257)])),
        ("listclaims", json!([1])),
    ] {
        let outcome = api.call(method, &params);
        assert!(!error_of(&outcome).is_empty(), "{method} {params}");
    }
    assert_eq!(state(), before);
}

#[test]
fn 本文が要求の形でなければ_400_を返す() {
    let stage = Stage::new();
    for (i, body) in [
        "",
        "{}",
        "null",
        "[]",
        r#"{"method":1,"params":[]}"#,
        r#"{"method":"listbannedpubkeys","params":{}}"#,
        r#"{"method":"listbannedpubkeys","method":"banpubkey"}"#,
        r#"{"method":"listbannedpubkeys"} x"#,
        "\u{fffd}",
        &"[".repeat(1000),
    ]
    .into_iter()
    .enumerate()
    {
        let mut signed = Signed::for_body(body.as_bytes());
        signed.created_at = NOW - 60 + u64::try_from(i).unwrap();
        let call = stage.accept(&signed).unwrap();
        let outcome = stage.answer(&call, body.as_bytes());
        assert_eq!(outcome.status, 400, "{body}");
        assert_eq!(error_of(&outcome), NOT_A_REQUEST);
    }
}

#[test]
fn params_の省略と_知らない項目は許す() {
    let stage = Stage::new();
    let body = br#"{"jsonrpc":"2.0","id":1,"method":"listbannedpubkeys"}"#;
    let call = stage.accept(&Signed::for_body(body)).unwrap();
    let outcome = stage.answer(&call, body);
    assert_eq!(result_of(&outcome), json!([]));
}

#[test]
fn 変更は_管理者と対象と結果を記録する() {
    let api = Sequence::new(Stage::new());
    let key = "0a".repeat(32);
    let lines = lines_logged_by(|| {
        let outcome = api.call("banpubkey", &json!([key, "spam"]));
        let expected = ChangeRecord {
            admin: SigningKey::from_seed(ADMIN).pubkey().into(),
            method: "banpubkey",
            target: key.clone(),
            result: ChangeResult::Done,
        };
        assert_eq!(outcome.change, Some(expected));
        assert_eq!(api.call("listbannedpubkeys", &json!([])).change, None);
    });
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("banpubkey") && lines[0].contains(&key));
}

fn make_unwritable(path: &std::path::Path) {
    std::fs::remove_file(path).unwrap();
    std::fs::create_dir(path).unwrap();
    std::fs::write(path.join("occupied"), "").unwrap();
}

#[test]
fn 保存できない変更は_500_を返して取り消す() {
    let api = Sequence::new(Stage::new());
    make_unwritable(&api.stage.config.management.state_file);
    let outcome = api.call("blockip", &json!(["192.0.2.1"]));
    assert_eq!(outcome.status, 500);
    assert_eq!(error_of(&outcome), NOT_SAVED);
    assert!(!outcome.has_blocked_a_source);
    assert_eq!(outcome.change.unwrap().result, ChangeResult::NotSaved);
    assert_eq!(api.result("listblockedips", &json!([])), json!([]));
}

#[test]
fn 禁止したときだけ_保存済みのイベントの消去を依頼する() {
    let api = Sequence::new(Stage::new());
    let key = [0x0a; 32];
    let params = json!([hex::encode(&key)]);
    for (method, expected) in [
        ("banpubkey", Some(Banned::Author(key.into()))),
        ("banpubkey", Some(Banned::Author(key.into()))),
        ("unbanpubkey", None),
        ("allowpubkey", None),
        ("unallowpubkey", None),
        ("banevent", Some(Banned::Event(key.into()))),
        ("unbanevent", None),
        ("allowevent", None),
        ("unallowevent", None),
    ] {
        assert_eq!(api.result(method, &params), TRUE, "{method}");
        assert_eq!(api.stage.take_ordered(), Vec::from_iter(expected));
    }
    api.result("disallowkind", &json!([1]));
    api.result("blockip", &json!(["192.0.2.1"]));
    api.call("banpubkey", &json!(["0A"]));
    assert_eq!(api.stage.take_ordered(), []);
}

#[test]
fn 保存できなかった禁止では_消去を依頼しない() {
    let api = Sequence::new(Stage::new());
    make_unwritable(&api.stage.config.management.state_file);
    let outcome = api.call("banpubkey", &json!(["0a".repeat(32)]));
    assert_eq!(outcome.change.unwrap().result, ChangeResult::NotSaved);
    assert_eq!(api.stage.take_ordered(), []);
}

#[test]
fn 一覧が上限に達して拒否した禁止では_消去を依頼しない() {
    let api = Sequence::new(Stage::new());
    let fill = |state: &mut State| {
        for decisions in [&mut state.pubkeys, &mut state.events] {
            fill_until_refused(|key| decisions.decide(Decision::Ban, key, String::new()).is_ok());
        }
        Ok::<_, Infallible>(())
    };
    api.stage.management.moderation.change(fill).unwrap();
    for method in ["banpubkey", "banevent"] {
        let outcome = api.call(method, &json!(["0a".repeat(32)]));
        assert_eq!(outcome.status, 200);
        assert_eq!(outcome.change.unwrap().result, ChangeResult::Refused);
        assert_eq!(api.stage.take_ordered(), [], "{method}");
    }
}

#[test]
fn メンバーを禁止すると_一覧から外して発行し_保存済みのイベントの消去も依頼する() {
    let (mut stage, recorded) = Stage::with_membership_and_publisher();
    let working = stage.eraser.clone();
    let (failing, _) = writer_reporting(Some(false));
    stage.eraser = Eraser::new(failing);
    let mut api = Sequence::new(stage);
    let member = json!(["0a".repeat(32)]);
    assert_eq!(api.result("allowpubkey", &member), TRUE);
    assert_eq!(kinds_published(&recorded), [8000, 13534]);

    let not_erased = api.call("banpubkey", &member);
    assert_eq!(not_erased.status, 500);
    assert_eq!(error_of(&not_erased), NOT_ERASED);
    assert_eq!(kinds_published(&recorded), [8001, 13534]);
    assert_eq!(api.result("listallowedpubkeys", &json!([])), json!([]));

    api.stage.eraser = working;
    assert_eq!(api.result("banpubkey", &member), TRUE);
    let author = Banned::Author([0x0a; 32].into());
    assert_eq!(api.stage.take_ordered(), [author]);
    assert_eq!(kinds_published(&recorded), [0_u16; 0]);

    api.result("allowpubkey", &member);
    assert_eq!(api.result("banpubkey", &member), TRUE);
    assert_eq!(api.stage.take_ordered(), [author]);
    assert_eq!(kinds_published(&recorded), [8000, 8001, 13534, 13534]);
}

#[test]
fn リレー自身の公開鍵は禁止できず_イベントも消さない() {
    let (stage, recorded) = Stage::with_membership_and_publisher();
    let api = Sequence::new(stage);
    let relay = json!([hex::encode(&SigningKey::from_seed(RELAY).pubkey())]);
    let refused = api.call("banpubkey", &relay);
    assert_eq!(refused.status, 200);
    assert_eq!(error_of(&refused), BANS_THE_RELAY);
    assert_eq!(refused.change.unwrap().result, ChangeResult::Refused);
    assert_eq!(api.result("listbannedpubkeys", &json!([])), json!([]));
    assert_eq!(api.stage.take_ordered(), []);
    assert_eq!(kinds_published(&recorded), [0_u16; 0]);
    assert_eq!(api.result("unbanpubkey", &relay), TRUE);

    let without_key = Sequence::new(Stage::new());
    assert_eq!(without_key.result("banpubkey", &relay), TRUE);
}

#[test]
fn 設定で無効にすれば_禁止しても消去を依頼しない() {
    let mut stage = Stage::new();
    stage.config.management.erase_banned_events = false;
    stage.restart();
    let api = Sequence::new(stage);
    for method in ["banpubkey", "banevent"] {
        assert_eq!(api.result(method, &json!(["0a".repeat(32)])), TRUE);
    }
    assert_eq!(api.stage.take_ordered(), []);
}

#[test]
fn 消去を確認できなければ_500_を返して禁止は残し_呼び直せば依頼し直す() {
    let (stopped, _) = channel();
    let (failing, _) = writer_reporting(Some(false));
    let (silent, _) = writer_reporting(None);
    let mut api = Sequence::new(Stage::new());
    let params = json!(["0a".repeat(32)]);
    let working = api.stage.eraser.clone();
    for writer in [stopped, failing, silent] {
        api.stage.eraser = Eraser::with_patience(writer, Duration::from_millis(100));
        let outcome = api.call("banpubkey", &params);
        assert_eq!(outcome.status, 500);
        assert_eq!(error_of(&outcome), NOT_ERASED);
        assert_eq!(outcome.change.unwrap().result, ChangeResult::NotErased);
        let banned = api.result("listbannedpubkeys", &json!([]));
        assert_eq!(banned.as_array().unwrap().len(), 1);
    }
    api.stage.eraser = working;
    assert_eq!(api.result("banpubkey", &params), TRUE);
    assert_eq!(api.stage.take_ordered().len(), 1);
}

#[test]
fn 認証の失敗の警告は_理由ごとに間隔を空ける() {
    let stage = Stage::new();
    let signed = Signed::for_body(LIST);
    let lines = lines_logged_by(|| {
        for _ in 0..100 {
            let _ = stage.accept_head(&signed.head(""), NOW);
            let _ = stage.accept_head(&signed.head("Authorization: x\r\n"), NOW);
        }
    });
    assert_eq!(lines.len(), 2, "{lines:?}");
}

proptest! {
    #[test]
    fn どのような認証ヘッダーでも_panic_せず拒否する(
        token in "[A-Za-z0-9+/=]{0,64}|[ -~]{0,64}",
        json in "\\{(\"(id|pubkey|kind|tags|sig)\":(1|\"x\"|\\[\\]|\\[\\[\\]\\]),?){0,6}\\}",
    ) {
        let verifier = Verifier::new(vec![[1; 32]], vec![URL.to_owned()]);
        let signed = Signed::for_body(LIST);
        for token in [token, STANDARD.encode(json)] {
            let head = signed.head(&format!("Authorization: Nostr {token}\r\n"));
            let request = parse_request(head.as_bytes(), 1 << 20).unwrap().unwrap();
            prop_assert!(verifier.verify(&request, NOW).is_err());
        }
    }
}
