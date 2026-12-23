use serde_json::{Value, json};
use tungstenite::Message;

use crate::common::{Client, TestRelay, event_message, note, now};

const BURST: usize = 5;

fn slow_refill() -> TestRelay {
    TestRelay::start(|config| {
        config.limits.req_rate_per_sec = 1;
        config.limits.req_burst = u32::try_from(BURST).unwrap();
    })
}

fn auth_message() -> String {
    event_message(&note(1, now(), "")).replacen("EVENT", "AUTH", 1)
}

fn is_rate_limited(reply: &Value) -> bool {
    reply[0] == "NOTICE" && reply[1].as_str().unwrap().starts_with("rate-limited: ")
}

fn send_all(client: &mut Client, messages: &[Message]) {
    for message in messages {
        client.socket.write(message.clone()).unwrap();
    }
    client.socket.flush().unwrap();
}

#[test]
fn auth_と不正メッセージも_req_レートで計上し_超過時に_id_を読めなければ_notice_で拒否する() {
    let unidentified = [
        Message::text(auth_message()),
        Message::text("x"),
        Message::text(r#"["REQ",1,{}]"#),
        Message::text(json!(["REQ", "s".repeat(65), {}]).to_string()),
        Message::text(r#"["EVENT",{}]"#),
        Message::binary(vec![1]),
    ];
    for message in unidentified {
        let relay = slow_refill();
        let mut client = relay.connect();
        send_all(&mut client, &vec![message.clone(); BURST * 4]);
        let replies: Vec<_> = (0..BURST * 4).map(|_| client.recv()).collect();
        let (allowed, refused) = replies.split_at(BURST);
        assert!(
            !allowed.iter().any(is_rate_limited),
            "{message}: {allowed:?}"
        );
        let refused = refused
            .iter()
            .filter(|reply| is_rate_limited(reply))
            .count();
        assert!(refused >= BURST * 2, "{message}: {refused}");
    }
}

#[test]
fn 解析できない_req_と_count_と_event_は_レート制限を超えても_id_と待機時間を付けて拒否する() {
    let id = "ab".repeat(32);
    for (message, expected) in [
        (json!(["REQ", "s", {"limit": -1}]), json!(["CLOSED", "s"])),
        (json!(["COUNT", "s"]), json!(["CLOSED", "s"])),
        (json!(["EVENT", {"id": id}]), json!(["OK", id, false])),
    ] {
        let relay = slow_refill();
        let mut client = relay.connect();
        let sent = vec![Message::text(message.to_string()); BURST * 4];
        send_all(&mut client, &sent);
        let expected = expected.as_array().unwrap();
        let mut refused = 0;
        for _ in &sent {
            let reply = client.recv();
            let (target, reason) = reply.as_array().unwrap().split_at(expected.len());
            assert_eq!(target, expected, "{message}");
            match reason {
                [reason] => assert!(reason.as_str().unwrap().starts_with("invalid: ")),
                [reason, wait] => {
                    assert_eq!(reason, "rate-limited: too many requests");
                    let wait: u64 = wait.as_str().unwrap().parse().unwrap();
                    assert!((1..=1000).contains(&wait), "{wait}");
                    refused += 1;
                }
                other => panic!("理由と待機時間のはず: {other:?}"),
            }
        }
        assert!(refused >= BURST * 2, "{message}: {refused}");
    }
}

#[test]
fn close_は計上せず_レート制限で拒否した不正_req_も_closed_を返して既存購読を終了させる() {
    let relay = slow_refill();
    let mut client = relay.connect();
    for id in ["s", "kept"] {
        client.query(id, json!({"kinds": [1], "limit": 0}));
    }
    let close = Message::text(json!(["CLOSE", "other"]).to_string());
    send_all(&mut client, &vec![close; BURST * 10]);
    let mut spent = vec![Message::text("x"); BURST * 4];
    spent.push(Message::text(r#"["REQ","s",{"limit":-1}]"#));
    send_all(&mut client, &spent);
    let replies: Vec<_> = spent.iter().map(|_| client.recv()).collect();
    assert!(!is_rate_limited(&replies[0]), "{:?}", replies[0]);
    let last = replies.last().unwrap();
    assert_eq!((&last[0], &last[1]), (&json!("CLOSED"), &json!("s")));
    assert_eq!(last[2], "rate-limited: too many requests");

    let event = note(1, now(), "残った購読にだけ届く");
    relay.connect().publish_accepted(&event);
    assert_eq!(client.recv()[1], "kept");
    client.expect_silence();
}

#[test]
fn 対応しない_count_は_レート制限を超えても_closed_で拒否する() {
    for (nip45, nip50, filter) in [
        (false, false, json!({"kinds": [1]})),
        (true, true, json!({"search": "nostr"})),
    ] {
        let relay = TestRelay::start(|config| {
            config.nips.nip45 = nip45;
            config.nips.nip50 = nip50;
            config.limits.req_rate_per_sec = 1;
            config.limits.req_burst = 1;
        });
        let mut client = relay.connect();
        let count = Message::text(json!(["COUNT", "c", filter]).to_string());
        send_all(&mut client, &vec![count; BURST]);
        let replies: Vec<_> = (0..BURST).map(|_| client.recv()).collect();
        for reply in &replies {
            assert_eq!((&reply[0], &reply[1]), (&json!("CLOSED"), &json!("c")));
        }
        let reason = |reply: &Value| reply[2].as_str().unwrap().to_owned();
        assert!(reason(&replies[0]).starts_with("unsupported: "));
        assert!(
            replies
                .iter()
                .any(|reply| reason(reply).starts_with("rate-limited: "))
        );
    }
}
