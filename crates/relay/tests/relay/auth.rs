use std::collections::HashSet;

use sabotenic_proto::Event;
use sabotenic_proto::signing::SigningKey;
use sabotenic_relay::config::{Config, PublicUrl};
use serde_json::{Value, json};
use tungstenite::Message;

use crate::common::{Client, TestRelay, event_message, hex_id, note, now};
use crate::metrics::{read_metrics, serve_metrics};

const KIND_AUTHENTICATION: u16 = 22242;
const URL: &str = "wss://relay.example/";
const NOT_SUPPORTED: &str = "error: authentication is not supported";
const WRONG_CHALLENGE: &str =
    "invalid: `challenge` tag does not match the challenge sent on this connection";
const WRONG_RELAY: &str = "invalid: `relay` tag does not match the URL of this relay";
const FOR_AUTHOR_UNAUTHENTICATED: &str =
    "auth-required: this event may only be published by its author";
const FOR_AUTHOR_RESTRICTED: &str = "restricted: this event may only be published by its author";
const READING_REFUSED: &str = "auth-required: this relay only serves authenticated users";
const WRITING_REFUSED: &str =
    "auth-required: this relay only accepts events from authenticated users";

pub fn start(adjust: impl FnOnce(&mut Config)) -> TestRelay {
    TestRelay::start(|config| {
        config.nips.nip42 = true;
        config.server.public_url = Some(PublicUrl::try_from(URL.to_owned()).unwrap());
        adjust(config);
    })
}

fn challenged(relay: &TestRelay) -> (Client, String) {
    let mut client = relay.connect();
    let message = client.recv();
    assert_eq!(message[0], "AUTH", "{message}");
    assert_eq!(message.as_array().unwrap().len(), 2, "{message}");
    (client, message[1].as_str().unwrap().to_owned())
}

fn signed(seed: u64, created_at: u64, kind: u16, tags: &[[&str; 2]]) -> Event {
    let tags = tags
        .iter()
        .map(|tag| tag.map(str::to_owned).to_vec())
        .collect();
    SigningKey::from_seed(seed).sign_event(created_at, kind, tags, "")
}

fn answer(seed: u64, challenge: &str) -> Event {
    let tags = [["relay", URL], ["challenge", challenge]];
    signed(seed, now(), KIND_AUTHENTICATION, &tags)
}

fn auth_message(event: &Event) -> String {
    event_message(event).replacen("EVENT", "AUTH", 1)
}

fn authenticate(client: &mut Client, event: &Event) -> (bool, String) {
    client.send_text(auth_message(event));
    let ok = client.recv();
    assert_eq!((&ok[0], &ok[1]), (&json!("OK"), &json!(hex_id(event))));
    (ok[2].as_bool().unwrap(), ok[3].as_str().unwrap().to_owned())
}

fn accepted() -> (bool, String) {
    (true, String::new())
}

fn refused(reason: &str) -> (bool, String) {
    (false, reason.to_owned())
}

pub fn authenticate_as(client: &mut Client, seed: u64, challenge: &str) {
    let event = answer(seed, challenge);
    assert_eq!(authenticate(client, &event), accepted());
}

pub fn authenticated_as(relay: &TestRelay, seed: u64) -> Client {
    let (mut client, challenge) = challenged(relay);
    authenticate_as(&mut client, seed, &challenge);
    client
}

fn protected(seed: u64, kind: u16, content: &str) -> Event {
    let tags = vec![vec!["-".to_owned()]];
    SigningKey::from_seed(seed).sign_event(now(), kind, tags, content)
}

#[test]
fn 接続直後に_接続ごとに異なる_challenge_を_1_回だけ送る() {
    let relay = start(|_| {});
    let mut challenges = HashSet::new();
    for _ in 0..10 {
        let (mut client, challenge) = challenged(&relay);
        assert!(challenge.len() * 4 >= 128, "{challenge}");
        challenges.insert(challenge);
        assert!(client.query("s", json!({"kinds": [7]})).is_empty());
        client.publish_accepted(&note(1, now(), challenges.len().to_string()));
    }
    assert_eq!(challenges.len(), 10);
}

#[test]
fn 送った_challenge_と一致するときだけ認証する() {
    let relay = start(|_| {});
    let (mut client, challenge) = challenged(&relay);
    let (_other, challenge_of_other) = challenged(&relay);
    for wrong in ["", "x", &challenge_of_other, &challenge.to_uppercase()] {
        if wrong == challenge {
            continue;
        }
        let event = answer(1, wrong);
        assert_eq!(authenticate(&mut client, &event), refused(WRONG_CHALLENGE));
    }
    let without_tags = signed(1, now(), KIND_AUTHENTICATION, &[]);
    assert_eq!(
        authenticate(&mut client, &without_tags),
        refused(WRONG_CHALLENGE)
    );
    let event = answer(1, &challenge);
    for _ in 0..2 {
        assert_eq!(authenticate(&mut client, &event), accepted());
    }
}

#[test]
fn 計測値に_認証の成功と_失敗の理由と_認証を求めて拒否した数を出す() {
    let relay = start(|config| {
        serve_metrics(config);
        config.auth.required_to_read = true;
        config.auth.required_to_write = true;
    });
    let (mut client, challenge) = challenged(&relay);
    client.send(json!(["REQ", "s", {"kinds": [1]}]));
    assert_eq!(client.recv(), json!(["CLOSED", "s", READING_REFUSED]));
    let event = note(1, now(), "a");
    assert_eq!(client.publish(&event), refused(WRITING_REFUSED));
    assert!(!authenticate(&mut client, &answer(1, "x")).0);
    assert!(authenticate(&mut client, &answer(1, &challenge)).0);
    client.send_text("[\"AUTH\",{}]");
    client.recv();
    client.publish_accepted(&event);

    let page = read_metrics(&relay);
    assert_eq!(page.value("sabotenic_authentications_total"), 1.0);
    let failed = |reason| page.labeled("sabotenic_authentications_failed_total", reason);
    assert_eq!((failed("wrong_challenge"), failed("malformed")), (1.0, 1.0));
    assert_eq!(page.sum("sabotenic_authentications_failed_total"), 2.0);
    assert_eq!(
        page.labeled("sabotenic_messages_received_total", "AUTH"),
        3.0
    );
    let closed = page.labeled("sabotenic_requests_closed_total", "auth_required");
    let events = page.labeled("sabotenic_events_refused_total", "auth_required");
    assert_eq!((closed, events), (1.0, 1.0));
}

#[test]
fn 時刻と_kind_と_url_と署名のどれかが誤っていれば認証しない() {
    let relay = start(|_| {});
    let (mut client, challenge) = challenged(&relay);
    let with = |created_at: u64, kind: u16, url: &str| {
        let tags = [["relay", url], ["challenge", &challenge]];
        signed(1, created_at, kind, &tags)
    };
    let right = with(now(), KIND_AUTHENTICATION, URL);
    let wrong_signature = Event {
        sig: note(1, now(), "x").sig,
        ..right.clone()
    };
    let of_another = Event {
        pubkey: SigningKey::from_seed(2).pubkey(),
        ..right.clone()
    };
    for (event, expected) in [
        (
            with(now() - 700, KIND_AUTHENTICATION, URL),
            "invalid: authentication event creation date is too far off",
        ),
        (
            with(now() + 700, KIND_AUTHENTICATION, URL),
            "invalid: authentication event creation date is too far off",
        ),
        (
            with(now(), 1, URL),
            "invalid: authentication event must be of kind 22242",
        ),
        (
            with(now(), KIND_AUTHENTICATION, "wss://other.example/"),
            WRONG_RELAY,
        ),
        (
            with(now(), KIND_AUTHENTICATION, "wss://relay.example/other"),
            WRONG_RELAY,
        ),
        (wrong_signature, "invalid: event signature is invalid"),
        (of_another, "invalid: event id does not match its content"),
    ] {
        let (is_accepted, reason) = authenticate(&mut client, &event);
        assert!(!is_accepted && reason.starts_with(expected), "{reason}");
    }
    let mine = protected(1, 1, "本人の投稿");
    assert_eq!(client.publish(&mine), refused(FOR_AUTHOR_UNAUTHENTICATED));
    for created_at in [now() - 500, now() + 500] {
        let event = with(created_at, KIND_AUTHENTICATION, "WSS://Relay.Example:443");
        assert_eq!(authenticate(&mut client, &event), accepted());
    }
    client.publish_accepted(&mine);
}

#[test]
fn 複数の公開鍵を認証でき_すべてを認証済みとして扱い_上限を超えた分だけ拒否する() {
    let relay = start(|config| config.auth.max_pubkeys_per_connection = 2);
    let (mut client, challenge) = challenged(&relay);
    for seed in [1, 2] {
        let event = answer(seed, &challenge);
        assert_eq!(authenticate(&mut client, &event), accepted());
    }
    let (is_accepted, reason) = authenticate(&mut client, &answer(3, &challenge));
    assert!(!is_accepted);
    assert_eq!(
        reason,
        "error: too many authenticated public keys on this connection (at most 2)"
    );
    for seed in [1, 2] {
        client.publish_accepted(&protected(seed, 1, "x"));
    }
    let of_third = protected(3, 1, "x");
    assert_eq!(client.publish(&of_third), refused(FOR_AUTHOR_RESTRICTED));
}

#[test]
fn 認証は接続ごとで_再接続すると無効になり_前の_challenge_は使えない() {
    let relay = start(|_| {});
    let (mut first, challenge) = challenged(&relay);
    let event = answer(1, &challenge);
    assert_eq!(authenticate(&mut first, &event), accepted());
    first.publish_accepted(&protected(1, 1, "1"));

    let (mut second, _) = challenged(&relay);
    let next = protected(1, 1, "2");
    assert_eq!(second.publish(&next), refused(FOR_AUTHOR_UNAUTHENTICATED));
    assert_eq!(authenticate(&mut second, &event), refused(WRONG_CHALLENGE));
    assert_eq!(second.publish(&next), refused(FOR_AUTHOR_UNAUTHENTICATED));
    first.publish_accepted(&next);
}

#[test]
fn 保護されたイベントは_認証済みの本人からだけ受け付けて_配信する() {
    let relay = start(|_| {});
    let (mut reader, _) = challenged(&relay);
    assert!(reader.query("s", json!({"kinds": [1, 20001]})).is_empty());
    let (mut anonymous, _) = challenged(&relay);
    let mut other = authenticated_as(&relay, 2);
    let mut author = authenticated_as(&relay, 1);
    for kind in [1, 20001] {
        let event = protected(1, kind, "本人の投稿");
        assert_eq!(
            anonymous.publish(&event),
            refused(FOR_AUTHOR_UNAUTHENTICATED)
        );
        assert_eq!(other.publish(&event), refused(FOR_AUTHOR_RESTRICTED));
        author.publish_accepted(&event);
        assert_eq!(reader.recv()[2]["id"], hex_id(&event));
        assert_eq!(
            anonymous.publish(&event),
            refused(FOR_AUTHOR_UNAUTHENTICATED)
        );
        assert_eq!(other.publish(&event), refused(FOR_AUTHOR_RESTRICTED));
    }
    reader.expect_silence();
}

#[test]
fn nip_70_を無効にすると_認証済みの本人の保護されたイベントも拒否する() {
    let relay = start(|config| config.nips.nip70 = false);
    let mut author = authenticated_as(&relay, 1);
    assert_eq!(
        author.publish(&protected(1, 1, "x")),
        refused("blocked: this relay does not accept protected events")
    );
    author.publish_accepted(&note(1, now(), "x"));
}

#[test]
fn 認証イベントは_event_で届いても保存も配信もしない() {
    for is_enabled in [true, false] {
        let relay = start(|config| config.nips.nip42 = is_enabled);
        let connect = || match is_enabled {
            true => challenged(&relay).0,
            false => relay.connect(),
        };
        let (mut reader, mut client) = (connect(), connect());
        let filter = json!({"kinds": [KIND_AUTHENTICATION]});
        assert!(reader.query("s", filter.clone()).is_empty());
        assert_eq!(
            client.publish(&answer(1, "x")),
            refused("blocked: authentication events are neither stored nor broadcast")
        );
        assert!(client.query("s", filter).is_empty());
        reader.expect_silence();
    }
}

#[test]
fn 認証イベントが_event_で届いても_書き込みの認証と日時の範囲の理由を先に返す() {
    let relay = start(|config| {
        config.auth.required_to_write = true;
        config.limits.created_at_future_secs = 900;
    });
    let (mut client, challenge) = challenged(&relay);
    assert_eq!(client.publish(&answer(1, "x")), refused(WRITING_REFUSED));

    let auth = answer(1, &challenge);
    assert_eq!(authenticate(&mut client, &auth), accepted());
    let (is_accepted, reason) = client.publish(&signed(1, now() + 3600, KIND_AUTHENTICATION, &[]));
    assert!(!is_accepted && reason.starts_with("invalid:"), "{reason}");
    assert_eq!(
        client.publish(&answer(1, "x")),
        refused("blocked: authentication events are neither stored nor broadcast")
    );
}

#[test]
fn 書き込みに認証を求めると_認証するまで投稿だけを拒否し_ほかの人の投稿も認証後は受け付ける() {
    let relay = start(|config| config.auth.required_to_write = true);
    let limitation = relay.information()["limitation"].clone();
    assert_eq!(limitation["auth_required"], false);
    assert_eq!(limitation["restricted_writes"], false);

    let (mut client, challenge) = challenged(&relay);
    let events = [note(1, now(), "自分"), note(2, now(), "ほかの人")];
    for event in &events {
        assert_eq!(client.publish(event), refused(WRITING_REFUSED));
    }
    assert!(client.query("s", json!({"kinds": [1]})).is_empty());
    client.send(json!(["CLOSE", "s"]));
    let event = answer(1, &challenge);
    assert_eq!(authenticate(&mut client, &event), accepted());
    for event in &events {
        client.publish_accepted(event);
    }
}

#[test]
fn 読み取りに認証を求めると_認証するまで_req_と_count_と_neg_open_を拒否する() {
    let relay = start(|config| {
        config.auth.required_to_read = true;
        config.nips.nip77 = true;
    });
    let limitation = relay.information()["limitation"].clone();
    assert_eq!(limitation["auth_required"], false);

    let (mut client, challenge) = challenged(&relay);
    let event = note(1, now(), "x");
    client.publish_accepted(&event);
    let (req, count) = (
        json!(["REQ", "r", {"kinds": [1]}]),
        json!(["COUNT", "c", {"kinds": [1]}]),
    );
    for (request, id) in [(&req, "r"), (&count, "c")] {
        client.send(request.clone());
        assert_eq!(client.recv(), json!(["CLOSED", id, READING_REFUSED]));
    }
    let open = json!(["NEG-OPEN", "s", {"kinds": [1]}, "6100000200"]);
    client.send(open.clone());
    assert_eq!(client.recv(), json!(["NEG-ERR", "s", READING_REFUSED]));
    client.publish_accepted(&note(1, now(), "拒否した購読には届かない"));
    client.expect_silence();

    let auth = answer(3, &challenge);
    assert_eq!(authenticate(&mut client, &auth), accepted());
    assert_eq!(client.query("r", json!({"kinds": [1]})).len(), 2);
    client.send(count);
    assert_eq!(client.recv(), json!(["COUNT", "c", {"count": 2}]));
    client.send(open);
    assert_eq!(client.recv()[0], "NEG-MSG");
}

#[test]
fn 読み書きの両方に認証を求めるときだけ_auth_required_を通知する() {
    let relay = start(|config| {
        config.auth.required_to_read = true;
        config.auth.required_to_write = true;
    });
    let information = relay.information();
    assert_eq!(information["limitation"]["auth_required"], true);
    assert_eq!(information["limitation"]["restricted_writes"], false);
    let supported = information["supported_nips"].as_array().unwrap();
    assert!(supported.contains(&json!(42)), "{supported:?}");
}

#[test]
fn auth_は_req_と同じ枠でレート制限し_超過時も_ok_の_false_で待機時間を返す() {
    const BURST: usize = 3;
    for is_enabled in [true, false] {
        let relay = start(|config| {
            config.nips.nip42 = is_enabled;
            config.limits.req_rate_per_sec = 1;
            config.limits.req_burst = u32::try_from(BURST).unwrap();
        });
        let mut client = relay.connect();
        let challenge = match is_enabled {
            true => client.recv()[1].as_str().unwrap().to_owned(),
            false => String::new(),
        };
        let event = answer(1, &challenge);
        for _ in 0..BURST * 4 {
            let message = Message::text(auth_message(&event));
            client.socket.write(message).unwrap();
        }
        client.socket.flush().unwrap();
        let replies: Vec<Value> = (0..BURST * 4).map(|_| client.recv()).collect();
        for reply in &replies {
            assert_eq!(
                (&reply[0], &reply[1]),
                (&json!("OK"), &json!(hex_id(&event)))
            );
        }
        for reply in &replies[..BURST] {
            assert_eq!(reply[2], is_enabled, "{reply}");
        }
        let limited: Vec<_> = replies
            .iter()
            .filter(|reply| reply[3] == "rate-limited: too many requests")
            .collect();
        assert!(limited.len() >= BURST * 2, "{replies:?}");
        for reply in limited {
            assert_eq!(reply[2], false);
            let wait: u64 = reply[4].as_str().unwrap().parse().unwrap();
            assert!((1..=1000).contains(&wait), "{reply}");
        }
    }
}

#[test]
fn 無効なら_challenge_を送らず_auth_を_ok_の_false_で拒否する() {
    let relay = start(|config| config.nips.nip42 = false);
    let supported = relay.information()["supported_nips"].clone();
    assert!(!supported.as_array().unwrap().contains(&json!(42)));
    let mut client = relay.connect();
    client.expect_silence();
    let event = answer(1, "x");
    assert_eq!(authenticate(&mut client, &event), refused(NOT_SUPPORTED));
    assert_eq!(
        client.publish(&protected(1, 1, "x")),
        refused("blocked: this relay does not accept protected events")
    );
    client.publish_accepted(&note(1, now(), "x"));
}
