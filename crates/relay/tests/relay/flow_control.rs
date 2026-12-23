use sabotenic_proto::signing::SigningKey;
use serde_json::{Value, json};
use tungstenite::Message;

use crate::common::{TestRelay, author, event_message, hex_id, note, now};

const LARGE: usize = 100_000;
const MORE_THAN_SOCKET_BUFFERS: u64 = 300;

fn small_buffers(config: &mut sabotenic_relay::config::Config) {
    config.storage.map_size_mib = 128;
    config.storage.query_budget = 32;
    config.storage.query_slice_bytes = 4096;
    config.limits.send_buffer_bytes = 4 * config.limits.max_message_bytes;
}

#[test]
fn 読むのが遅い接続の問い合わせは待たせるだけで_新しいイベントは_eose_のあとに届く() {
    let relay = TestRelay::start(small_buffers);
    let mut publisher = relay.connect();
    let mut slow = relay.connect();
    let base = now() - 1000;
    let large_note = |i| note(1, base - i, "x".repeat(LARGE));
    slow.watch_for_delivery_of(&large_note(MORE_THAN_SOCKET_BUFFERS - 1));
    for i in 0..MORE_THAN_SOCKET_BUFFERS {
        publisher.publish_accepted(&large_note(i));
    }
    slow.wait_for_watched_delivery();

    let filter = json!({"kinds": [1], "limit": 500});
    slow.send(json!(["REQ", "slow", filter]));
    let first = slow.recv();
    assert_eq!(first[0], "EVENT");

    let fresh = note(2, now(), "新しい");
    publisher.publish_accepted(&fresh);
    let mut other = relay.connect();
    assert_eq!(
        other
            .query("other", json!({"kinds": [1], "limit": 3}))
            .len(),
        3
    );

    let mut stored = 1;
    loop {
        let message = slow.recv();
        if message[0] == "EOSE" {
            break;
        }
        assert_ne!(message[2]["id"], hex_id(&fresh));
        stored += 1;
    }
    assert_eq!(stored, MORE_THAN_SOCKET_BUFFERS);
    assert_eq!(slow.recv()[2]["id"], hex_id(&fresh));
}

#[test]
fn 問い合わせの途中に届きすぎたら_その購読だけを閉じる() {
    let relay = TestRelay::start(small_buffers);
    let mut publisher = relay.connect();
    let base = now() - 1000;
    for i in 0..MORE_THAN_SOCKET_BUFFERS {
        publisher.publish_accepted(&note(1, base - i, "x".repeat(LARGE)));
    }
    let mut slow = relay.connect();
    slow.query("live", json!({"kinds": [7], "limit": 0}));
    slow.send(json!(["REQ", "slow", {"kinds": [1], "limit": 500}]));
    assert_eq!(slow.recv()[1], "slow");
    let base = now();
    for i in 0..3 {
        publisher.publish_accepted(&note(2, base - i, "y".repeat(LARGE)));
    }
    let closed = loop {
        let message = slow.recv();
        if message[0] != "EVENT" {
            break message;
        }
    };
    assert_eq!((&closed[0], &closed[1]), (&json!("CLOSED"), &json!("slow")));
    let reaction = SigningKey::from_seed(3).sign_event(now(), 7, vec![], "+");
    publisher.publish_accepted(&reaction);
    assert_eq!(slow.recv()[1], "live");
}

#[test]
fn 上限の何倍も読み残した接続だけを_猶予を待たずに切る() {
    let relay = TestRelay::start(|config| {
        small_buffers(config);
        config.limits.send_buffer_grace_secs = 3600;
    });
    let mut slow = relay.connect();
    let mut quick = relay.connect();
    slow.query("s", json!({"kinds": [1], "limit": 0}));
    quick.query("s", json!({"kinds": [1], "limit": 0}));
    let mut publisher = relay.connect();
    let base = now();
    for i in 0..MORE_THAN_SOCKET_BUFFERS {
        let event = note(1, base - i, "x".repeat(LARGE));
        publisher.publish_accepted(&event);
        assert_eq!(quick.recv()[2]["id"], hex_id(&event));
    }
    let mut received = 0;
    while let Ok(Message::Text(_)) = slow.socket.read() {
        received += 1;
    }
    assert!(received < MORE_THAN_SOCKET_BUFFERS, "{received}");
}

#[test]
fn 書き込みバッファ枠が小さくても全員が_ok_を受け取る() {
    let relay = TestRelay::start(|config| {
        config.storage.write_queue_bytes = config.limits.max_message_bytes;
        config.storage.map_size_mib = 64;
    });
    let publishers: Vec<_> = (0..6)
        .map(|seed| {
            let mut client = relay.connect();
            std::thread::spawn(move || {
                let key = SigningKey::from_seed(seed);
                let events: Vec<_> = (0..60)
                    .map(|i| {
                        let kind = if i % 3 == 0 { 20000 } else { 1 };
                        key.sign_event(now(), kind, vec![], format!("{i}{}", "z".repeat(20_000)))
                    })
                    .collect();
                for event in &events {
                    client.send_text(event_message(event));
                }
                let mut accepted: Vec<String> = events
                    .iter()
                    .map(|_| {
                        let ok = client.recv();
                        assert_eq!(ok[2], true, "{ok}");
                        ok[1].as_str().unwrap().to_owned()
                    })
                    .collect();
                accepted.sort();
                let mut sent: Vec<String> = events.iter().map(hex_id).collect();
                sent.sort();
                assert_eq!(accepted, sent);
                author(&events[0])
            })
        })
        .collect();
    let authors: Vec<String> = publishers
        .into_iter()
        .map(|publisher| publisher.join().unwrap())
        .collect();
    let mut client = relay.connect();
    client.send(json!(["COUNT", "c", {"authors": authors}]));
    assert_eq!(client.recv(), json!(["COUNT", "c", {"count": 6 * 40}]));
}

#[test]
fn 多くの購読を同時に開いても_それぞれが全部を受け取る() {
    let relay = TestRelay::start(|config| {
        config.storage.query_budget = 5;
        config.storage.query_slice_bytes = 2000;
    });
    let mut client = relay.connect();
    let base = now();
    for i in 0..60 {
        client.publish_accepted(&note(1, base - i, "n"));
    }
    for id in 0..20 {
        client.send(json!(["REQ", id.to_string(), {"kinds": [1]}]));
    }
    let mut received = [0; 20];
    let mut finished = 0;
    while finished < 20 {
        let message: Value = client.recv();
        let id: usize = message[1].as_str().unwrap().parse().unwrap();
        match message[0].as_str().unwrap() {
            "EVENT" => received[id] += 1,
            "EOSE" => {
                assert_eq!(received[id], 60);
                finished += 1;
            }
            _ => panic!("{message}"),
        }
    }
}

#[test]
fn 大きいイベントがまとめて届いても_読んでいる接続は切られない() {
    const PUBLISHERS: u64 = 4;
    const EVENTS_PER_PUBLISHER: u64 = 25;
    let base = now();
    for kind in [1, 20_001] {
        let relay = TestRelay::start(|config| {
            config.server.workers = 2;
            config.storage.map_size_mib = 128;
        });
        let readers: Vec<_> = (0..4)
            .map(|_| {
                let mut reader = relay.connect();
                reader.query("s", json!({"kinds": [kind], "limit": 0}));
                std::thread::spawn(move || {
                    let mut ids: Vec<String> = (0..PUBLISHERS * EVENTS_PER_PUBLISHER)
                        .map(|_| reader.recv()[2]["id"].as_str().unwrap().to_owned())
                        .collect();
                    ids.sort();
                    ids
                })
            })
            .collect();
        let publishers: Vec<_> = (0..PUBLISHERS)
            .map(|seed| {
                let mut client = relay.connect();
                let key = SigningKey::from_seed(seed + 1);
                let events: Vec<_> = (0..EVENTS_PER_PUBLISHER)
                    .map(|i| key.sign_event(base - i, kind, vec![], "x".repeat(130_000)))
                    .collect();
                std::thread::spawn(move || {
                    for event in &events {
                        client.send_text(event_message(event));
                    }
                    for _ in &events {
                        assert_eq!(client.recv()[2], true);
                    }
                    events.iter().map(hex_id).collect::<Vec<_>>()
                })
            })
            .collect();
        let mut published: Vec<String> = publishers
            .into_iter()
            .flat_map(|publisher| publisher.join().unwrap())
            .collect();
        published.sort();
        for reader in readers {
            assert_eq!(reader.join().unwrap(), published, "kind {kind}");
        }
    }
}
