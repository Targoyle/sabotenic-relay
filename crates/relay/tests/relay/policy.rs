use sabotenic_proto::Event;
use sabotenic_proto::signing::SigningKey;
use serde_json::{Value, json};

use crate::common::{TestRelay, hex_id, note, now};

fn event_of(kind: u16, tags: &[&[&str]]) -> Event {
    let tags = tags
        .iter()
        .map(|tag| tag.iter().map(|&element| element.to_owned()).collect())
        .collect();
    SigningKey::from_seed(1).sign_event(now(), kind, tags, "")
}

fn information(relay: &TestRelay) -> Value {
    let response = relay
        .http("GET / HTTP/1.1\r\nHost: relay.example\r\nAccept: application/nostr+json\r\n\r\n");
    let (_, body) = response.split_once("\r\n\r\n").unwrap();
    serde_json::from_str(body).unwrap()
}

#[test]
fn 保護されたイベントは_保存しない_kind_も断り_保存も配信もしない() {
    let relay = TestRelay::start(|_| {});
    assert_eq!(
        information(&relay)["supported_nips"],
        json!([1, 9, 11, 40, 45, 70])
    );
    let mut reader = relay.connect();
    assert!(reader.query("s", json!({"limit": 500})).is_empty());
    let mut client = relay.connect();
    for kind in [1, 0, 20001, 30023] {
        for tags in [
            &[&["-"][..]][..],
            &[&["t", "x"], &["-"]],
            &[&["-", "extra"]],
        ] {
            let (accepted, reason) = client.publish(&event_of(kind, tags));
            assert!(!accepted, "{kind} {tags:?}");
            assert_eq!(
                reason,
                "blocked: this relay does not accept protected events"
            );
        }
    }
    let unprotected = event_of(1, &[&["t", "-"], &["--"]]);
    client.publish_accepted(&unprotected);
    assert_eq!(reader.recv()[2]["id"], hex_id(&unprotected));
    reader.expect_silence();
    assert_eq!(client.query("s", json!({"limit": 500})).len(), 1);
}

#[test]
fn 許可した_kind_だけを受け_問い合わせと保存済みのイベントは変えない() {
    let mut relay = TestRelay::start(|_| {});
    assert_eq!(
        information(&relay)["limitation"]["restricted_writes"],
        false
    );
    let stored_before = event_of(7, &[]);
    relay.connect().publish_accepted(&stored_before);

    relay.adjust(|config| config.limits.allowed_kinds = vec![1, 20001]);
    relay.restart();
    assert_eq!(information(&relay)["limitation"]["restricted_writes"], true);

    let mut reader = relay.connect();
    let stored = reader.query("s", json!({"kinds": [1, 7, 20001, 20002]}));
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0]["id"], hex_id(&stored_before));
    let mut client = relay.connect();
    for kind in [7, 5, 20002] {
        let (accepted, reason) = client.publish(&event_of(kind, &[]));
        assert!(!accepted, "{kind}");
        assert_eq!(
            reason,
            "blocked: this relay does not accept events of this kind"
        );
    }
    for event in [note(1, now(), "x"), event_of(20001, &[])] {
        client.publish_accepted(&event);
        assert_eq!(reader.recv()[2]["id"], hex_id(&event));
    }
    reader.expect_silence();
    client.send(json!(["COUNT", "c", {"kinds": [7, 20002]}]));
    assert_eq!(client.recv(), json!(["COUNT", "c", {"count": 1}]));
}
