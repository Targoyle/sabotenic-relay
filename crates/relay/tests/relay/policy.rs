use sabotenic_proto::Event;
use sabotenic_proto::signing::SigningKey;
use serde_json::json;

use crate::common::{TestRelay, hex_id, note, now};

fn event_of(kind: u16, tags: &[&[&str]]) -> Event {
    let tags = tags
        .iter()
        .map(|tag| tag.iter().map(|&element| element.to_owned()).collect())
        .collect();
    SigningKey::from_seed(1).sign_event(now(), kind, tags, "")
}

#[test]
fn 保護イベントはエフェメラルも拒否し_保存も配信もしない() {
    let relay = TestRelay::start(|_| {});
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
fn 保護されたイベントを埋め込んだリポストを拒否し_埋め込まないリポストは受け付ける() {
    let relay = TestRelay::start(|_| {});
    let mut client = relay.connect();
    let repost = |kind, content: &str| {
        let tags = vec![vec!["e".to_owned(), "0".repeat(64)]];
        SigningKey::from_seed(2).sign_event(now(), kind, tags, content)
    };
    let mut json = Vec::new();
    event_of(1, &[&["-"]]).write_json(&mut json);
    let protected = String::from_utf8(json).unwrap();
    for kind in [6, 16] {
        let (accepted, reason) = client.publish(&repost(kind, &protected));
        assert!(!accepted, "{kind}");
        assert_eq!(
            reason,
            "blocked: reposts of protected events must not embed the reposted event"
        );
        client.publish_accepted(&repost(kind, ""));
    }
    assert_eq!(client.query("s", json!({"kinds": [6, 16]})).len(), 2);
}

#[test]
fn 許可した_kind_のみ受理し_クエリと保存済みイベントには影響しない() {
    let mut relay = TestRelay::start(|_| {});
    assert_eq!(
        relay.information()["limitation"]["restricted_writes"],
        false
    );
    let stored_before = event_of(7, &[]);
    relay.connect().publish_accepted(&stored_before);

    relay.adjust(|config| config.limits.allowed_kinds = vec![1, 20001]);
    relay.restart();
    assert_eq!(
        relay.information()["limitation"]["restricted_writes"],
        false
    );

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

#[test]
fn 長い本文と_data_url_を拒否し_クエリと保存済みイベントには影響しない() {
    const TOO_LONG: &str = "invalid: event content is longer than 100 characters";
    const HAS_DATA_URL: &str = "blocked: this relay does not accept events with base64 data URLs";
    let mut relay = TestRelay::start(|_| {});
    let limitation = &relay.information()["limitation"];
    assert!(limitation.get("max_content_length").is_none());
    let sign = |seed: u64, kind: u16, content: &str| {
        SigningKey::from_seed(seed).sign_event(now(), kind, vec![], content)
    };
    let picture = format!("data:image/png;base64,{}", "A".repeat(64));
    let long = "長".repeat(101);
    let stored_before = [sign(1, 1, &long), sign(1, 1, &picture)];
    for event in &stored_before {
        relay.connect().publish_accepted(event);
    }

    relay.adjust(|config| {
        config.limits.max_content_length = 100;
        config.limits.max_content_length_by_kind = [(7, 3), (30023, 0)].into();
        config.limits.refuse_data_urls = true;
    });
    relay.restart();
    let limitation = &relay.information()["limitation"];
    assert_eq!(limitation["max_content_length"], 100);

    let mut reader = relay.connect();
    assert_eq!(reader.query("s", json!({"limit": 500})).len(), 2);
    let mut client = relay.connect();
    for (event, reason) in [
        (&stored_before[0], TOO_LONG),
        (&stored_before[1], HAS_DATA_URL),
        (&sign(2, 20001, &long), TOO_LONG),
        (&sign(2, 20001, &picture), HAS_DATA_URL),
        (&event_of(1, &[&["image", &picture]]), HAS_DATA_URL),
        (
            &sign(2, 7, "いいね！"),
            "invalid: event content is longer than 3 characters",
        ),
    ] {
        assert_eq!(client.publish(event), (false, reason.to_owned()));
    }
    for event in [
        sign(2, 1, &"長".repeat(100)),
        sign(2, 20001, &"🌵".repeat(100)),
        sign(2, 30023, &long),
    ] {
        client.publish_accepted(&event);
        assert_eq!(reader.recv()[2]["id"], hex_id(&event));
    }
    reader.expect_silence();
    client.send(json!(["COUNT", "c", {"limit": 500}]));
    assert_eq!(client.recv(), json!(["COUNT", "c", {"count": 4}]));
}
