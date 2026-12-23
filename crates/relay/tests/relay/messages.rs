use sabotenic_proto::Event;
use sabotenic_proto::signing::SigningKey;
use serde_json::{Value, json};
use tungstenite::Message;

use crate::common::{TestRelay, author, event_message, hex_id, note, now};

fn ids(events: &[Value]) -> Vec<String> {
    events
        .iter()
        .map(|event| event["id"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn 投稿したイベントを_問い合わせと配信のどちらでも受け取る() {
    let relay = TestRelay::start(|_| {});
    let first = note(1, now() - 10, "保存済み");
    let second = note(1, now(), "新しい");
    let mut publisher = relay.connect();
    publisher.publish_accepted(&first);

    let mut readers: Vec<_> = (0..6).map(|_| relay.connect()).collect();
    for reader in &mut readers {
        let stored = reader.query("s", json!({"authors": [author(&first)]}));
        assert_eq!(ids(&stored), [hex_id(&first)]);
        assert_eq!(stored[0]["content"], "保存済み");
    }
    publisher.publish_accepted(&second);
    for reader in &mut readers {
        let live = reader.recv();
        assert_eq!((&live[0], &live[1]), (&json!("EVENT"), &json!("s")));
        assert_eq!(live[2]["id"], hex_id(&second));
    }
}

#[test]
fn 再起動しても保存したイベントが残る() {
    let mut relay = TestRelay::start(|_| {});
    let event = note(1, now(), "残る");
    relay.connect().publish_accepted(&event);
    relay.restart();
    let stored = relay.connect().query("s", json!({"ids": [hex_id(&event)]}));
    assert_eq!(ids(&stored), [hex_id(&event)]);
}

#[test]
fn 保存しない_kind_は全部のワーカーの購読へ配り_保存しない() {
    let relay = TestRelay::start(|_| {});
    let mut readers: Vec<_> = (0..6).map(|_| relay.connect()).collect();
    for reader in &mut readers {
        assert!(reader.query("s", json!({"kinds": [20001]})).is_empty());
    }
    let event = SigningKey::from_seed(1).sign_event(now(), 20001, vec![], "一度だけ");
    relay.connect().publish_accepted(&event);
    for reader in &mut readers {
        assert_eq!(reader.recv()[2]["id"], hex_id(&event));
    }
    assert!(
        relay
            .connect()
            .query("s", json!({"kinds": [20001]}))
            .is_empty()
    );
}

#[test]
fn 重複は署名検証せず受理し_保存済み_id_と異なる内容は拒否する() {
    let relay = TestRelay::start(|_| {});
    let event = note(1, now(), "本物");
    let mut client = relay.connect();
    client.publish_accepted(&event);

    let mut broken_signature = event.clone();
    broken_signature.sig = [0; 64];
    let (accepted, reason) = client.publish(&broken_signature);
    assert!(accepted && reason.starts_with("duplicate: "), "{reason}");

    let mut other_content = event.clone();
    other_content.content = "偽物".to_owned();
    let (accepted, reason) = client.publish(&other_content);
    assert!(!accepted && reason.starts_with("invalid: "), "{reason}");

    let mut unknown = note(1, now(), "署名が壊れている");
    unknown.sig = event.sig;
    let (accepted, reason) = client.publish(&unknown);
    assert!(!accepted && reason.starts_with("invalid: "), "{reason}");
}

#[test]
fn 目標難易度未満のイベントはエフェメラルも署名検証前に拒否し_id_エラーを優先して拒否する() {
    const DIFFICULTY: u32 = 8;
    let relay = TestRelay::start(|config| {
        config.nips.nip13 = true;
        config.limits.min_pow_difficulty = DIFFICULTY;
    });
    let mut client = relay.connect();
    let mut reader = relay.connect();
    reader.query("s", json!({"kinds": [1, 20001]}));
    let mine = |kind: u16, is_wanted: &dyn Fn(&Event) -> bool| {
        (0..)
            .map(|nonce: u32| {
                let tags = vec![vec![
                    "nonce".to_owned(),
                    nonce.to_string(),
                    DIFFICULTY.to_string(),
                ]];
                SigningKey::from_seed(1).sign_event(now(), kind, tags, "")
            })
            .find(is_wanted)
            .unwrap()
    };
    let has_worked = |event: &Event| event.id[0] == 0;
    for kind in [1, 20001] {
        let mut lazy = mine(kind, &|event| !has_worked(event));
        let (accepted, reason) = client.publish(&lazy);
        assert!(!accepted, "{reason}");
        assert!(reason.starts_with("pow: difficulty "), "{reason}");
        assert!(reason.ends_with(" is less than 8"), "{reason}");
        lazy.sig = [0; 64];
        assert!(client.publish(&lazy).1.starts_with("pow: "));
        lazy.id = [0; 32];
        assert!(client.publish(&lazy).1.starts_with("invalid: "));

        let worked = mine(kind, &has_worked);
        client.publish_accepted(&worked);
        assert_eq!(reader.recv()[2]["id"], hex_id(&worked));
    }
    reader.expect_silence();
}

#[test]
fn 古いバージョンは_ok_の_false_で拒否する() {
    let relay = TestRelay::start(|_| {});
    let key = SigningKey::from_seed(1);
    let mut client = relay.connect();
    client.publish_accepted(&key.sign_event(now(), 0, vec![], "新"));
    let (accepted, reason) = client.publish(&key.sign_event(now() - 5, 0, vec![], "旧"));
    assert!(!accepted && reason.starts_with("duplicate: "), "{reason}");
}

#[test]
fn 件数を返し_購読は作らない() {
    let relay = TestRelay::start(|_| {});
    let mut client = relay.connect();
    let base = now();
    for i in 0..5 {
        client.publish_accepted(&note(1, base - i, "n"));
    }
    client.send(json!(["COUNT", "c", {"kinds": [1], "limit": 2}]));
    assert_eq!(client.recv(), json!(["COUNT", "c", {"count": 5}]));
    client.publish_accepted(&note(1, now(), "あとから"));
    client.expect_silence();
}

#[test]
fn 最初のタグ条件の値が_1_つなら件数に_hyperloglog_のレジスタを添える() {
    let relay = TestRelay::start(|_| {});
    let mut client = relay.connect();
    let target = "0".repeat(64);
    let mut expected = [0u8; 256];
    for seed in 1..=5 {
        let key = SigningKey::from_seed(seed);
        let tags = vec![vec!["e".to_owned(), target.clone()]];
        let reaction = key.sign_event(now(), 7, tags, "+");
        client.publish_accepted(&reaction);
        let bits: String = reaction.pubkey[9..]
            .iter()
            .map(|byte| format!("{byte:08b}"))
            .collect();
        let rank = bits.find('1').unwrap() as u8 + 1;
        let register = &mut expected[usize::from(reaction.pubkey[8])];
        *register = rank.max(*register);
    }
    let hll: String = expected.iter().map(|rank| format!("{rank:02x}")).collect();
    client.send(json!(["COUNT", "c", {"kinds": [7], "#e": [target]}]));
    assert_eq!(
        client.recv(),
        json!(["COUNT", "c", {"count": 5, "hll": hll}])
    );

    let other = "1".repeat(64);
    for filter in [json!({"kinds": [7]}), json!({"#e": [target, other]})] {
        client.send(json!(["COUNT", "c", filter]));
        assert_eq!(client.recv(), json!(["COUNT", "c", {"count": 5}]));
    }
    client.send(json!(["COUNT", "c", {"#e": [target]}, {"kinds": [7]}]));
    assert_eq!(client.recv(), json!(["COUNT", "c", {"count": 5}]));
}

#[test]
fn 拒否した_req_は同_id_の購読を終了させ_拒否した_count_は終了させない() {
    let relay = TestRelay::start(|_| {});
    let mut client = relay.connect();
    client.query("a", json!({"kinds": [1]}));
    client.query("b", json!({"kinds": [1]}));
    client.query("c", json!({"kinds": [1]}));
    for (message, prefix) in [
        (json!(["REQ", "a", {"limit": -1}]), "invalid: "),
        (json!(["REQ", "b", {"#emoji": ["x"]}]), "unsupported: "),
        (json!(["COUNT", "c", {"limit": -1}]), "invalid: "),
        (json!(["COUNT", "c", {"search": "x"}]), "unsupported: "),
    ] {
        client.send(message.clone());
        let closed = client.recv();
        assert_eq!(closed[0], "CLOSED", "{message}: {closed}");
        assert_eq!(closed[1], message[1]);
        assert!(closed[2].as_str().unwrap().starts_with(prefix), "{closed}");
    }
    let event = note(1, now(), "x");
    relay.connect().publish_accepted(&event);
    assert_eq!(client.recv()[1], "c");
    client.expect_silence();
}

#[test]
fn 不正な購読_id_の要求にも_closed_で応答する() {
    let relay = TestRelay::start(|config| config.limits.max_subid_length = 8);
    let mut client = relay.connect();
    for id in ["", "123456789", &"長".repeat(100)] {
        for request in ["REQ", "COUNT"] {
            client.send(json!([request, id, {}]));
            let closed = client.recv();
            assert_eq!((&closed[0], &closed[1]), (&json!("CLOSED"), &json!(id)));
            assert!(closed[2].as_str().unwrap().starts_with("invalid: "));
        }
    }
}

#[test]
fn 読めないメッセージに_notice_で応答し_接続は維持する() {
    let relay = TestRelay::start(|_| {});
    let mut client = relay.connect();
    for garbage in ["", "x", "{}", "[]", r#"["WHAT"]"#] {
        client.send_text(garbage);
        assert_eq!(client.recv()[0], "NOTICE", "{garbage:?}");
    }
    client.socket.send(Message::binary(vec![0, 1, 2])).unwrap();
    assert_eq!(client.recv()[0], "NOTICE");
    client.publish_accepted(&note(1, now(), "まだ使える"));
}

#[test]
fn 一度に届いた大量のメッセージに順番どおり応答する() {
    let relay = TestRelay::start(|_| {});
    let mut client = relay.connect();
    let events: Vec<_> = (0..300).map(|i| note(1, now(), format!("{i}"))).collect();
    for (i, event) in events.iter().enumerate() {
        client
            .socket
            .write(Message::text(event_message(event)))
            .unwrap();
        client
            .socket
            .write(Message::text(json!(["NOPE", i]).to_string()))
            .unwrap();
    }
    client.socket.flush().unwrap();
    let mut accepted = Vec::new();
    let mut notices = 0;
    while accepted.len() < events.len() || notices < events.len() {
        let message = client.recv();
        match message[0].as_str().unwrap() {
            "OK" => {
                assert_eq!(message[2], true, "{message}");
                accepted.push(message[1].as_str().unwrap().to_owned());
            }
            "NOTICE" => notices += 1,
            _ => panic!("{message}"),
        }
    }
    assert_eq!(accepted, events.iter().map(hex_id).collect::<Vec<_>>());
}

#[test]
fn 削除済みイベントは再送されても拒否する() {
    let relay = TestRelay::start(|_| {});
    let key = SigningKey::from_seed(1);
    let event = note(1, now() - 5, "消す");
    let deletion = key.sign_event(now(), 5, vec![vec!["e".to_owned(), hex_id(&event)]], "");
    let mut client = relay.connect();
    client.publish_accepted(&event);
    client.publish_accepted(&deletion);
    let (accepted, reason) = client.publish(&event);
    assert!(!accepted && reason.starts_with("blocked: "), "{reason}");
}

#[test]
fn 認証には未対応と応答する() {
    let relay = TestRelay::start(|_| {});
    let event = SigningKey::from_seed(1).sign_event(now(), 22242, vec![], "");
    let mut client = relay.connect();
    client.send_text(event_message(&event).replacen("EVENT", "AUTH", 1));
    let ok = client.recv();
    assert_eq!((&ok[0], &ok[2]), (&json!("OK"), &json!(false)));
}
