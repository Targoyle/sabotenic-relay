use std::io::{Read, Write};
use std::net::IpAddr;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use sabotenic_proto::signing::SigningKey;
use sabotenic_proto::{Event, hex};
use sabotenic_relay::Relay;
use sabotenic_relay::config::Config;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use crate::common::*;
use crate::metrics::{read_metrics, serve_metrics};
use crate::sync::{set_of, synchronize};

pub const ADMIN: u64 = 100;
const URL: &str = "wss://relay.example/";
pub const TRUE: Value = Value::Bool(true);

pub fn with_management(config: &mut Config) {
    config.nips.nip86 = true;
    config.server.public_url = Some("wss://relay.example".to_owned().try_into().unwrap());
    config.management.admins = vec![SigningKey::from_seed(ADMIN).pubkey()];
    config.management.state_file = config.storage.path.with_file_name("management.json");
}

fn behind_proxy(config: &mut Config) {
    with_management(config);
    config.server.client_ip_header = "x-real-ip".to_owned();
    config.server.trusted_proxies = vec![IpAddr::from([127, 0, 0, 1])];
}

pub struct Admin {
    next: u64,
}

impl Admin {
    pub fn new() -> Self {
        Self { next: now() - 50 }
    }

    pub fn request(&mut self, method: &str, params: &Value) -> Vec<u8> {
        self.request_from("", method, params)
    }

    fn request_from(&mut self, more: &str, method: &str, params: &Value) -> Vec<u8> {
        let body = json!({"method": method, "params": params}).to_string();
        let authorization = authorization(ADMIN, self.next, body.as_bytes());
        self.next += 1;
        request(&format!("{authorization}{more}"), body.as_bytes())
    }

    pub fn call(&mut self, relay: &TestRelay, method: &str, params: &Value) -> Value {
        let request = self.request(method, params);
        result_of(&send(relay, &request))
    }
}

fn authorization(seed: u64, created_at: u64, body: &[u8]) -> String {
    let tag = |name: &str, value: &str| vec![name.to_owned(), value.to_owned()];
    let payload = hex::encode(Sha256::digest(body).as_slice());
    let tags = vec![
        tag("u", URL),
        tag("method", "POST"),
        tag("payload", &payload),
    ];
    let event = SigningKey::from_seed(seed).sign_event(created_at, 27235, tags, "");
    let mut json = Vec::new();
    event.write_json(&mut json);
    format!("Authorization: Nostr {}\r\n", STANDARD.encode(json))
}

fn request(headers: &str, body: &[u8]) -> Vec<u8> {
    let mut request = format!(
        "POST / HTTP/1.1\r\nHost: relay.example\r\nContent-Type: application/nostr+json+rpc\r\n\
         Content-Length: {}\r\n{headers}\r\n",
        body.len()
    )
    .into_bytes();
    request.extend_from_slice(body);
    request
}

pub fn send(relay: &TestRelay, request: &[u8]) -> String {
    let mut stream = relay.dial();
    stream.write_all(request).unwrap();
    read_to_end(stream)
}

pub fn read_to_end(mut stream: impl Read) -> String {
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    response
}

pub fn result_of(response: &str) -> Value {
    assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    assert!(head.contains("\r\nContent-Type: application/nostr+json+rpc\r\n"));
    assert!(head.contains("\r\nCache-Control: no-store\r\n"));
    assert!(head.contains("\r\nAccess-Control-Allow-Origin: *\r\n"));
    let reply: Value = serde_json::from_str(body).unwrap();
    assert!(reply.get("error").is_none(), "{reply}");
    reply["result"].clone()
}

fn status_of(response: &str) -> &str {
    response.split(' ').nth(1).unwrap_or_default()
}

fn refusal(relay: &TestRelay, event: &Event) -> String {
    let (is_accepted, message) = relay.connect().publish(event);
    assert!(!is_accepted);
    message
}

#[test]
fn 管理_api_は_有効にするまで存在しないリレーと同じ応答をする() {
    let relay = TestRelay::start(|config| {
        with_management(config);
        config.nips.nip86 = false;
    });
    let request = Admin::new().request("supportedmethods", &json!([]));
    let response = send(&relay, &request);
    assert_eq!(status_of(&response), "405");
    assert!(!response.contains("POST"));
}

#[test]
fn 禁止した公開鍵の投稿を拒否し_解除すると受け付ける() {
    let relay = TestRelay::start(with_management);
    let mut admin = Admin::new();
    let mut client = relay.connect();
    let reason = json!([author(&note(1, 0, "")), "secret reason"]);
    assert_eq!(admin.call(&relay, "banpubkey", &reason), TRUE);
    let banned = note(1, now(), "after");
    let (is_accepted, message) = client.publish(&banned);
    assert!(!is_accepted);
    assert_eq!(
        message,
        "blocked: this public key is banned from this relay"
    );
    client.publish_accepted(&note(2, now(), "other"));
    assert_eq!(
        admin.call(&relay, "listbannedpubkeys", &json!([])),
        json!([{"pubkey": author(&banned), "reason": "secret reason"}])
    );
    assert_eq!(admin.call(&relay, "unbanpubkey", &reason), TRUE);
    client.publish_accepted(&banned);
}

#[test]
fn 禁止した公開鍵からの消去依頼も受け付け_本人のイベントを消す() {
    let relay = TestRelay::start(|config| {
        with_management(config);
        config.nips.nip62 = true;
        config.management.only_allowed_pubkeys_can_write = true;
    });
    let mut admin = Admin::new();
    let mut client = relay.connect();
    let old = note(1, now() - 100, "old");
    let pubkey = json!([author(&old)]);
    assert_eq!(admin.call(&relay, "allowpubkey", &pubkey), TRUE);
    client.publish_accepted(&old);

    let names_every_relay = vec!["relay".to_owned(), "ALL_RELAYS".to_owned()];
    let ask = SigningKey::from_seed(1).sign_event(now(), 62, vec![names_every_relay], "");
    assert_eq!(admin.call(&relay, "banpubkey", &pubkey), TRUE);
    for (method, target) in [
        ("disallowkind", json!([62])),
        ("banevent", json!([hex_id(&ask)])),
    ] {
        assert_eq!(admin.call(&relay, method, &target), TRUE);
    }
    assert!(!client.publish(&note(1, now(), "banned")).0);
    client.publish_accepted(&ask);
    let left = client.query("s", json!({"authors": [author(&old)]}));
    let left: Vec<&Value> = left.iter().map(|event| &event["id"]).collect();
    assert_eq!(left, [&json!(hex_id(&ask))]);
}

#[test]
fn 禁止したイベントを拒否し_許可したイベントは_kind_の制限を受けない() {
    let relay = TestRelay::start(|config| {
        with_management(config);
        config.limits.allowed_kinds = vec![1];
    });
    let mut admin = Admin::new();
    let banned = note(1, now(), "banned");
    let reaction = SigningKey::from_seed(1).sign_event(now(), 7, vec![], "+");
    assert_eq!(
        admin.call(&relay, "banevent", &json!([hex_id(&banned)])),
        TRUE
    );
    let message = refusal(&relay, &banned);
    assert_eq!(message, "blocked: this event is banned from this relay");
    assert!(refusal(&relay, &reaction).starts_with("blocked: "));
    let params = json!([hex_id(&reaction)]);
    assert_eq!(admin.call(&relay, "allowevent", &params), TRUE);
    relay.connect().publish_accepted(&reaction);

    let forged = Event {
        content: "-".to_owned(),
        ..reaction
    };
    assert!(refusal(&relay, &forged).starts_with("invalid: "));
}

fn with_every_way_to_read(config: &mut Config) {
    with_management(config);
    config.nips.nip50 = true;
    config.search.memory_mib = 1;
    config.nips.nip77 = true;
}

fn publish_notes(client: &mut Client, seed: u64, count: u64) -> Vec<Event> {
    let start = now() - count;
    let notes = (0..count).map(|n| note(seed, start + n, format!("サボテン {n}")));
    let notes: Vec<Event> = notes.collect();
    for event in &notes {
        client.publish_accepted(event);
    }
    notes
}

pub fn found_in_every_way(client: &mut Client, filter: &Value) -> [u64; 4] {
    let stored = client.query("stored", filter.clone()).len();
    client.send(json!(["COUNT", "count", filter]));
    let counted = client.recv()[2]["count"].as_u64().unwrap();
    let mut search = filter.clone();
    search["search"] = json!("サボテン");
    let searched = client.query("search", search).len();
    let synchronized = synchronize(client, "sync", filter, &set_of([]), 60_000);
    let [stored, searched, synchronized] =
        [stored, searched, synchronized.need.len()].map(|found| u64::try_from(found).unwrap());
    for id in ["stored", "search"] {
        client.send(json!(["CLOSE", id]));
    }
    [stored, counted, searched, synchronized]
}

#[test]
fn 禁止した公開鍵の保存済みのイベントは_応答した時点で_どの方法でも読めない() {
    const COUNT: u64 = 100;
    let mut relay = TestRelay::start(|config| {
        with_every_way_to_read(config);
        config.storage.write_budget = 1;
    });
    let mut client = relay.connect();
    let banned = publish_notes(&mut client, 1, COUNT);
    let others = publish_notes(&mut client, 2, 3);
    let of = |event: &Event| json!({"authors": [author(event)]});
    let (of_banned, of_other) = (of(&banned[0]), of(&others[0]));
    wait_until("検索で見つかる", || {
        found_in_every_way(&mut client, &of_banned) == [COUNT; 4]
            && found_in_every_way(&mut client, &of_other) == [3; 4]
    });

    let mut admin = Admin::new();
    let params = json!([author(&banned[0])]);
    assert_eq!(admin.call(&relay, "banpubkey", &params), TRUE);
    assert_eq!(found_in_every_way(&mut client, &of_banned), [0; 4]);
    assert_eq!(found_in_every_way(&mut client, &of_other), [3; 4]);

    assert_eq!(admin.call(&relay, "unbanpubkey", &params), TRUE);
    assert_eq!(found_in_every_way(&mut client, &of_banned), [0; 4]);
    for event in &banned[..2] {
        client.publish_accepted(event);
    }
    wait_until("投稿し直したものだけが見つかる", || {
        found_in_every_way(&mut client, &of_banned) == [2; 4]
    });
    drop(client);
    relay.restart();
    let mut client = relay.connect();
    wait_until("再起動しても変わらない", || {
        found_in_every_way(&mut client, &of_banned) == [2; 4]
    });
    assert_eq!(found_in_every_way(&mut client, &of_other), [3; 4]);
}

#[test]
fn 禁止したイベントは_応答した時点で_どの方法でも読めない() {
    let relay = TestRelay::start(with_every_way_to_read);
    let mut client = relay.connect();
    let notes = publish_notes(&mut client, 1, 3);
    let author = json!({"authors": [author(&notes[0])]});
    wait_until("検索で見つかる", || {
        found_in_every_way(&mut client, &author) == [3; 4]
    });
    let mut admin = Admin::new();
    let params = json!([hex_id(&notes[1])]);
    assert_eq!(admin.call(&relay, "banevent", &params), TRUE);
    assert_eq!(found_in_every_way(&mut client, &author), [2; 4]);
    assert!(refusal(&relay, &notes[1]).starts_with("blocked: "));
    assert_eq!(admin.call(&relay, "unbanevent", &params), TRUE);
    assert_eq!(found_in_every_way(&mut client, &author), [2; 4]);
    client.publish_accepted(&notes[1]);
}

#[test]
fn 許可したイベントは_投稿した公開鍵を禁止しても残る() {
    let relay = TestRelay::start(with_management);
    let mut client = relay.connect();
    let notes = publish_notes(&mut client, 1, 3);
    let mut admin = Admin::new();
    let allowed = json!([hex_id(&notes[1])]);
    assert_eq!(admin.call(&relay, "allowevent", &allowed), TRUE);
    let params = json!([author(&notes[0])]);
    assert_eq!(admin.call(&relay, "banpubkey", &params), TRUE);
    let left = client.query("s", json!({}));
    assert_eq!(left.len(), 1);
    assert_eq!(left[0]["id"], hex_id(&notes[1]));
}

#[test]
fn 消さない設定なら_禁止しても保存済みのイベントを返し続ける() {
    let relay = TestRelay::start(|config| {
        with_management(config);
        config.management.erase_banned_events = false;
    });
    let mut client = relay.connect();
    let notes = publish_notes(&mut client, 1, 3);
    let mut admin = Admin::new();
    for (method, key) in [
        ("banpubkey", author(&notes[0])),
        ("banevent", hex_id(&notes[0])),
    ] {
        assert_eq!(admin.call(&relay, method, &json!([key])), TRUE);
    }
    assert!(refusal(&relay, &note(1, now(), "")).starts_with("blocked: "));
    assert_eq!(client.query("s", json!({})).len(), 3);
}

#[test]
fn kind_の変更はすぐに効く() {
    let relay = TestRelay::start(with_management);
    let mut admin = Admin::new();
    assert_eq!(admin.call(&relay, "disallowkind", &json!([1])), TRUE);
    let note = note(1, now(), "");
    assert!(refusal(&relay, &note).starts_with("blocked: "));
    assert_eq!(
        admin.call(&relay, "listdisallowedkinds", &json!([])),
        json!([1])
    );
    assert_eq!(admin.call(&relay, "allowkind", &json!([1])), TRUE);
    relay.connect().publish_accepted(&note);
}

#[test]
fn 許可した公開鍵だけが書き込めるリレーにできる() {
    let relay = TestRelay::start(|config| {
        with_management(config);
        config.management.only_allowed_pubkeys_can_write = true;
    });
    let limitation = &relay.information()["limitation"];
    assert_eq!(limitation["restricted_writes"], true);
    let note = note(1, now(), "");
    let message = refusal(&relay, &note);
    assert!(message.starts_with("restricted: "), "{message}");
    let params = json!([author(&note)]);
    assert_eq!(Admin::new().call(&relay, "allowpubkey", &params), TRUE);
    relay.connect().publish_accepted(&note);
}

#[test]
fn リレー情報の変更は_再起動しないで反映され_再起動しても残る() {
    let mut relay = TestRelay::start(|config| {
        with_management(config);
        config.info.description = "configured".to_owned();
    });
    let mut admin = Admin::new();
    for (method, value) in [
        ("changerelayname", "名前 \"1\""),
        ("changerelayicon", "https://relay.example/icon.png"),
    ] {
        assert_eq!(admin.call(&relay, method, &json!([value])), TRUE);
    }
    for _ in 0..2 {
        let information = relay.information();
        assert_eq!(information["name"], "名前 \"1\"");
        assert_eq!(information["description"], "configured");
        assert_eq!(information["icon"], "https://relay.example/icon.png");
        relay.restart();
    }
}

#[test]
fn 再起動しても_禁止は残り_使った認証イベントは使えない() {
    let mut relay = TestRelay::start(with_management);
    let mut admin = Admin::new();
    let note = note(1, now(), "");
    let ban = admin.request("banpubkey", &json!([author(&note)]));
    let unban = admin.request("unbanpubkey", &json!([author(&note)]));
    assert_eq!(result_of(&send(&relay, &ban)), TRUE);
    assert_eq!(result_of(&send(&relay, &unban)), TRUE);
    assert_eq!(
        result_of(&send(
            &relay,
            &admin.request("banpubkey", &json!([author(&note)]))
        )),
        TRUE
    );
    for _ in 0..2 {
        assert_eq!(status_of(&send(&relay, &unban)), "401");
        assert!(refusal(&relay, &note).starts_with("blocked: "));
        relay.restart();
    }
    relay.adjust(|config| config.nips.nip86 = false);
    relay.restart();
    assert!(refusal(&relay, &note).starts_with("blocked: "));
}

#[test]
fn 壊れた状態のファイルでは起動しない() {
    let mut relay = TestRelay::start(with_management);
    relay.stop();
    std::fs::write(relay.folder().join("management.json"), "{").unwrap();
    let mut config = small_config(relay.folder());
    with_management(&mut config);
    let error = Relay::start(config).unwrap_err();
    assert!(error.to_string().contains("management.json"), "{error}");
}

#[test]
fn 認証のない要求には_本文が届く前に_401_を返す() {
    let relay = TestRelay::start(with_management);
    let head = |headers: &str| request(headers, &[b' '; 1000])[..].to_vec();
    let stranger = authorization(1, now(), &[b' '; 1000]);
    for headers in ["", &stranger] {
        let mut whole = head(headers);
        whole.truncate(whole.len() - 1000);
        let response = send(&relay, &whole);
        assert_eq!(status_of(&response), "401", "{response}");
        assert!(response.contains("\r\nWWW-Authenticate: Nostr\r\n"));
        assert!(response.ends_with(r#"{"error":"unauthorized","result":null}"#));
    }
}

#[test]
fn 認証に失敗し続けた接続元には_429_と待ち時間を返し_ほかの接続元の管理者は受け付ける() {
    let relay = TestRelay::start(behind_proxy);
    let mut admin = Admin::new();
    let by_stranger = authorization(1, now(), b"{}");
    let refused = request(&format!("{by_stranger}X-Real-IP: 192.0.2.7\r\n"), b"{}");
    let response = std::iter::repeat_with(|| send(&relay, &refused))
        .take(1000)
        .find(|response| status_of(response) != "401")
        .unwrap();
    assert_eq!(status_of(&response), "429", "{response}");
    let (_, rest) = response.split_once("\r\nRetry-After: ").unwrap();
    let secs: u64 = rest.split_once("\r\n").unwrap().0.parse().unwrap();
    assert!((1..=60).contains(&secs), "{secs}");
    let (_, body) = response.split_once("\r\n\r\n").unwrap();
    let reply: Value = serde_json::from_str(body).unwrap();
    assert!(reply["result"].is_null());
    let error = reply["error"].as_str().unwrap();
    assert!(error.contains(&format!("in {secs} seconds")), "{error}");
    for (address, status) in [("192.0.2.7", "429"), ("192.0.2.8", "200")] {
        let from = format!("X-Real-IP: {address}\r\n");
        let valid = admin.request_from(&from, "supportedmethods", &json!([]));
        assert_eq!(status_of(&send(&relay, &valid)), status, "{address}");
    }
}

#[test]
fn 本文が分割されて届いても受け付け_改ざんした本文は拒否する() {
    let relay = TestRelay::start(with_management);
    let mut admin = Admin::new();
    let mut stream = relay.dial();
    let request = admin.request("listallowedkinds", &json!([]));
    for part in request.chunks(request.len() / 7) {
        stream.write_all(part).unwrap();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(result_of(&read_to_end(stream)), json!([]));

    let mut changed = admin.request("disallowkind", &json!([1]));
    let digit = changed.len() - 3;
    assert_eq!(changed[digit], b'1');
    changed[digit] = b'7';
    assert_eq!(status_of(&send(&relay, &changed)), "401");
    assert_eq!(
        admin.call(&relay, "listdisallowedkinds", &json!([])),
        json!([])
    );
}

#[test]
fn 本文の後ろに続くバイト列は読み捨てる() {
    let relay = TestRelay::start(with_management);
    let mut admin = Admin::new();
    let mut two = admin.request("disallowkind", &json!([1]));
    two.extend_from_slice(&admin.request("disallowkind", &json!([7])));
    assert_eq!(result_of(&send(&relay, &two)), TRUE);
    assert_eq!(
        admin.call(&relay, "listdisallowedkinds", &json!([])),
        json!([1])
    );
}

#[test]
fn 本文を待たせるクライアントには_認証できたときだけ続きを促す() {
    let relay = TestRelay::start(with_management);
    let expect = "Expect: 100-continue\r\n";
    let whole = Admin::new().request_from(expect, "listallowedkinds", &json!([]));
    let text = String::from_utf8(whole).unwrap();
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    let mut stream = relay.dial();
    stream
        .write_all(format!("{head}\r\n\r\n").as_bytes())
        .unwrap();
    let mut permission = [0; 25];
    stream.read_exact(&mut permission).unwrap();
    assert_eq!(&permission, b"HTTP/1.1 100 Continue\r\n\r\n");
    stream.write_all(body.as_bytes()).unwrap();
    assert_eq!(result_of(&read_to_end(stream)), json!([]));

    let response = send(&relay, &request(expect, b"")[..]);
    assert_eq!(status_of(&response), "401");
}

#[test]
fn 本文が届かない要求は_時間の上限で切断する() {
    let relay = TestRelay::start(|config| {
        with_management(config);
        config.limits.handshake_timeout_secs = 1;
    });
    let mut whole = Admin::new().request("disallowkind", &json!([1]));
    whole.pop();
    assert_eq!(send(&relay, &whole), "");
    let listed = Admin::new().call(&relay, "listdisallowedkinds", &json!([]));
    assert_eq!(listed, json!([]));
}

#[test]
fn 上限までの本文を受け付け_超える本文は読まずに拒否する() {
    let relay = TestRelay::start(|config| {
        with_management(config);
        config.management.max_body_bytes = 4096;
    });
    let body = |len: usize| {
        let mut body = br#"{"method":"listallowedkinds"}"#.to_vec();
        body.resize(len, b' ');
        body
    };
    let whole = body(4096);
    let accepted = request(&authorization(ADMIN, now(), &whole), &whole);
    assert_eq!(result_of(&send(&relay, &accepted)), json!([]));
    let whole = body(4097);
    let mut refused = request(&authorization(ADMIN, now(), &whole), &whole);
    refused.truncate(refused.len() - whole.len());
    assert_eq!(status_of(&send(&relay, &refused)), "413");
}

#[test]
fn 禁止した接続元の接続を切り_新しい接続も拒否する() {
    let relay = TestRelay::start(|config| {
        behind_proxy(config);
        serve_metrics(config);
    });
    let mut admin = Admin::new();
    let from = |address| [("X-Real-IP", address)];
    let connect = |address| relay.try_connect_with(&from(address));
    let mut blocked: Vec<_> = (0..6).map(|_| connect("192.0.2.1").ok().unwrap()).collect();
    let mut other = connect("192.0.2.2").ok().unwrap();
    let admin_address = "X-Real-IP: 192.0.2.9\r\n";

    let own = admin.request_from(admin_address, "blockip", &json!(["192.0.2.9"]));
    let response = send(&relay, &own);
    assert_eq!(status_of(&response), "200");
    assert!(response.contains(r#""result":null"#), "{response}");

    let block = admin.request_from(admin_address, "blockip", &json!(["192.0.2.1", "abuse"]));
    assert_eq!(result_of(&send(&relay, &block)), TRUE);
    for client in &mut blocked {
        assert_eq!(client.wait_for_close(), Some(1008));
    }
    other.publish_accepted(&note(1, now(), ""));
    assert_eq!(connect("192.0.2.1").err(), Some(403));
    assert!(connect("192.0.2.9").is_ok());
    let refused = "sabotenic_connections_refused_total";
    let page = read_metrics(&relay);
    assert_eq!(page.labeled(refused, "source_blocked"), 1.0);
    assert_eq!(page.sum(refused), 1.0);

    let unblock = admin.request_from(admin_address, "unblockip", &json!(["192.0.2.1"]));
    assert_eq!(result_of(&send(&relay, &unblock)), TRUE);
    assert!(connect("192.0.2.1").is_ok());
}

#[test]
fn 同時の変更はすべて残り_同じ要求は_1_つだけが成功する() {
    let relay = TestRelay::start(with_management);
    let mut admin = Admin::new();
    let requests: Vec<_> = (1..=20)
        .map(|kind| admin.request("disallowkind", &json!([kind])))
        .collect();
    let same = admin.request("disallowkind", &json!([100]));
    let succeeded = std::thread::scope(|scope| {
        for request in &requests {
            scope.spawn(|| assert_eq!(result_of(&send(&relay, request)), TRUE));
        }
        let attempts: Vec<_> = (0..10)
            .map(|_| scope.spawn(|| status_of(&send(&relay, &same)) == "200"))
            .collect();
        let succeeded = attempts.into_iter().map(|attempt| attempt.join().unwrap());
        succeeded.filter(|has_succeeded| *has_succeeded).count()
    });
    assert_eq!(succeeded, 1);
    let listed = admin.call(&relay, "listdisallowedkinds", &json!([]));
    let expected: Vec<u64> = (1..=20).chain([100]).collect();
    assert_eq!(listed, json!(expected));
}

#[test]
fn 変更と_http_の要求をアクセスログに記録する() {
    let mut relay = TestRelay::start(|config| {
        with_management(config);
        config.access_log.enabled = true;
        config.access_log.dir = config.storage.path.with_file_name("log");
    });
    let mut admin = Admin::new();
    assert_eq!(admin.call(&relay, "disallowkind", &json!([4])), TRUE);
    admin.call(&relay, "listdisallowedkinds", &json!([]));
    let unauthorized = request("", b"{}");
    assert_eq!(status_of(&send(&relay, &unauthorized)), "401");
    relay.stop();

    let folder = std::fs::read_dir(relay.folder().join("log")).unwrap();
    let text: String = folder
        .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
        .collect();
    let lines: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let changes: Vec<_> = lines.iter().filter(|line| line["e"] == "change").collect();
    let [change] = changes[..] else {
        panic!("変更は 1 行のはず: {text}");
    };
    let key = SigningKey::from_seed(ADMIN).pubkey();
    for (name, expected) in [
        ("admin", json!(hex::encode(&key))),
        ("method", json!("disallowkind")),
        ("target", json!("4")),
        ("result", json!("done")),
        ("src", json!("127.0.0.1")),
    ] {
        assert_eq!(change[name], expected, "{name}");
    }
    let mut statuses: Vec<_> = lines
        .iter()
        .filter(|line| line["e"] == "http" && line["method"] == "POST")
        .map(|line| line["status"].as_u64().unwrap())
        .collect();
    statuses.sort_unstable();
    assert_eq!(statuses, [200, 200, 401]);
}

#[test]
fn 呼び出しを_結果ごとに計測値に数える() {
    let relay = TestRelay::start(|config| {
        with_management(config);
        serve_metrics(config);
    });
    let mut admin = Admin::new();
    let banned = note(1, now(), "");
    for method in ["supportedmethods", "listbannedpubkeys"] {
        admin.call(&relay, method, &json!([]));
    }
    assert_eq!(
        admin.call(&relay, "banpubkey", &json!([author(&banned)])),
        TRUE
    );
    for (method, params) in [
        ("blockip", json!(["127.0.0.1"])),
        ("secretmethod", json!([])),
        ("banpubkey", json!(["secret"])),
    ] {
        let response = send(&relay, &admin.request(method, &params));
        assert!(response.contains(r#""result":null"#), "{response}");
    }
    let body = br#"{"method":"listbannedpubkeys","params":[]}"#;
    let by_stranger = request(&authorization(1, now(), body), body);
    let for_another_body = request(&authorization(ADMIN, now(), b"{}"), body);
    for refused in [by_stranger, for_another_body] {
        assert_eq!(status_of(&send(&relay, &refused)), "401");
    }
    let of_unknown_type = "POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 0\r\n\r\n";
    assert_eq!(status_of(&relay.http(of_unknown_type)), "415");

    let page = read_metrics(&relay);
    let calls = |result| page.labeled("sabotenic_management_calls_total", result);
    assert_eq!(calls("answered"), 2.0);
    assert_eq!(calls("changed"), 1.0);
    assert_eq!(calls("change_refused"), 1.0);
    assert_eq!(calls("change_not_saved"), 0.0);
    assert_eq!(calls("not_erased"), 0.0);
    assert_eq!(calls("invalid"), 3.0);
    assert_eq!(calls("unauthorized"), 2.0);
    assert_eq!(page.sum("sabotenic_management_calls_total"), 9.0);
    let responses = |status| page.labeled("sabotenic_http_responses_total", status);
    assert_eq!(
        (responses("200"), responses("401"), responses("415")),
        (6.0, 2.0, 1.0)
    );
    assert_eq!(page.sum("sabotenic_http_responses_total"), 9.0);
}
