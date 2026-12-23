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
fn auth_と不正メッセージも_req_レートで計上し_超過時は_notice_で拒否する() {
    let unreadable = [
        Message::text(auth_message()),
        Message::text("x"),
        Message::text(r#"["REQ","s",{"limit":-1}]"#),
        Message::text(r#"["EVENT",{}]"#),
        Message::binary(vec![1]),
    ];
    for message in unreadable {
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
fn close_は計上せず_レート制限で拒否した不正_req_は既存購読を終了させない() {
    let relay = slow_refill();
    let mut client = relay.connect();
    client.query("s", json!({"kinds": [1], "limit": 0}));
    let close = Message::text(json!(["CLOSE", "other"]).to_string());
    send_all(&mut client, &vec![close; BURST * 10]);
    let mut spent = vec![Message::text("x"); BURST * 4];
    spent.push(Message::text(r#"["REQ","s",{"limit":-1}]"#));
    send_all(&mut client, &spent);
    let replies: Vec<_> = spent.iter().map(|_| client.recv()).collect();
    assert!(!is_rate_limited(&replies[0]), "{:?}", replies[0]);
    assert!(is_rate_limited(replies.last().unwrap()));

    let event = note(1, now(), "まだ届く");
    relay.connect().publish_accepted(&event);
    assert_eq!(client.recv()[1], "s");
}
