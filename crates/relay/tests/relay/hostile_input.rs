use sabotenic_proto::signing::SigningKey;
use sabotenic_relay::config::Config;
use serde_json::{Value, json};
use tungstenite::{Bytes, Message};

use crate::auth;
use crate::common::{Client, author, event_message, hex_id, is_read_timeout, note, now};
use crate::metrics::{page_where, serve_metrics};

const CONNECTIONS: u64 = 120;
const MOST_BYTES_OF_EMPTY_INDEXES: f64 = 3.0 * 2048.0;
const FINAL_REPLIES: [&str; 7] = [
    "NOTICE", "OK", "CLOSED", "EOSE", "COUNT", "NEG-ERR", "NEG-MSG",
];
const INSERTED: [&str; 14] = [
    "[",
    "]",
    "{",
    "\"",
    ",",
    "null",
    "-1",
    "1e400",
    "18446744073709551616",
    "\u{0}",
    "\\ud800",
    "\u{202e}🌵",
    "[[[[[[[[",
    ",\"limit\":0",
];

struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 % sides as u64).unwrap()
    }

    fn pick<'v, T: ?Sized>(&mut self, values: &[&'v T]) -> &'v T {
        values[self.roll(values.len())]
    }
}

fn valid_message(dice: &mut Dice, round: u64) -> String {
    let kind = u16::try_from([0, 1, 5, 62, 1059, 20_000, 30_023, 65_535][dice.roll(8)]).unwrap();
    let created_at = [0, now(), now() + 5, u64::MAX][dice.roll(4)];
    let tags = [
        vec![],
        vec!["d".to_owned()],
        vec!["e".to_owned(), String::new()],
        vec!["expiration".to_owned(), u64::MAX.to_string()],
        vec!["t".to_owned(), "x".repeat(600)],
    ];
    let tag = tags[dice.roll(tags.len())].clone();
    let event =
        SigningKey::from_seed(round % 5).sign_event(created_at, kind, vec![tag], "\0\u{7f}");
    let id = ["a", "b", "🌵"][dice.roll(3)];
    let filters = [
        json!({}),
        json!({"kinds": [1], "limit": 2}),
        json!({"authors": [author(&event)], "since": 0, "until": u64::MAX}),
        json!({"#t": ["x"], "limit": u64::MAX}),
        json!({"authors": (0..900).map(|n| format!("{n:064x}")).collect::<Vec<_>>()}),
    ];
    let filter = &filters[dice.roll(filters.len())];
    match dice.roll(9) {
        0 | 1 => event_message(&event),
        2 | 3 => json!(["REQ", id, filter]).to_string(),
        4 => json!(["COUNT", id, filter]).to_string(),
        5 => json!(["CLOSE", id]).to_string(),
        6 => json!(["NEG-OPEN", id, filter, "6100000200"]).to_string(),
        7 => json!(["NEG-MSG", id, "61000001ff"]).to_string(),
        _ => event_message(&event).replacen("EVENT", "AUTH", 1),
    }
}

fn boundary(text: &str, near: usize) -> usize {
    (0..=near)
        .rev()
        .find(|at| text.is_char_boundary(*at))
        .unwrap_or_default()
}

fn broken(dice: &mut Dice, text: &str) -> String {
    let at = boundary(text, dice.roll(text.len() + 1));
    let (before, after) = text.split_at(at);
    let skipped = boundary(after, dice.roll(12).min(after.len()));
    match dice.roll(5) {
        0 => before.to_owned(),
        1 => format!("{before}{}", &after[skipped..]),
        2 => format!("{before}{}{after}", dice.pick(&INSERTED)),
        3 => format!("{before}{}{after}", &after[..skipped]),
        _ => format!("{before}{}{after}", dice.pick(&INSERTED).repeat(2_000)),
    }
}

fn expects_reply(text: &str) -> bool {
    !["[\"CLOSE\"", "[\"NEG-CLOSE\""]
        .iter()
        .any(|silent| text.starts_with(silent))
}

fn wait_for_replies(client: &mut Client, text: &str) {
    let token = Bytes::from_static(b"after");
    client.socket.send(Message::Ping(token.clone())).unwrap();
    let mut has_reply = !expects_reply(text);
    let mut has_pong = false;
    while !(has_reply && has_pong) {
        match client.socket.read() {
            Ok(Message::Text(reply)) => {
                let reply: Value = serde_json::from_str(&reply).unwrap();
                has_reply = has_reply || FINAL_REPLIES.contains(&reply[0].as_str().unwrap());
            }
            Ok(Message::Pong(payload)) => has_pong = has_pong || payload == token,
            Ok(Message::Ping(_)) => {}
            Err(error) if is_read_timeout(&error) => panic!("時間内に応答しない: {text:.300}"),
            other => panic!("接続が続くはず: {other:?}: {text:.300}"),
        }
    }
}

fn enable_everything(config: &mut Config) {
    serve_metrics(config);
    config.nips.nip04 = true;
    config.nips.nip37 = true;
    config.nips.nip50 = true;
    config.nips.nip59 = true;
    config.nips.nip62 = true;
    config.nips.nip77 = true;
    config.nips.nip78 = true;
    config.limits.max_connections_per_ip = 0;
    config.limits.write_cost_per_sec_per_ip = 0;
    config.limits.write_cost_burst_per_ip = 0;
}

#[test]
fn 固定シードの不正な入力を続けて送っても_応答を続け_切断後に使用量が_0_に戻る() {
    let mut relay = auth::start(enable_everything);
    let mut witness = relay.connect();
    assert_eq!(witness.recv()[0], "AUTH");
    let mut left_behind = Vec::new();
    for round in 0..CONNECTIONS {
        let mut dice = Dice((round + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let mut client = relay.connect();
        for _ in 0..dice.roll(12) {
            let valid = valid_message(&mut dice, round);
            let text = match dice.roll(3) {
                0 => valid,
                _ => broken(&mut dice, &valid),
            };
            client.send_text(text.clone());
            if dice.roll(3) > 0 {
                wait_for_replies(&mut client, &text);
            }
        }
        match dice.roll(3) {
            0 => drop(client),
            1 => {
                client.socket.close(None).unwrap();
                client.wait_for_close();
            }
            _ => left_behind.push(client),
        }
        if round % 10 == 0 {
            let event = note(100, now(), round.to_string());
            witness.publish_accepted(&event);
            assert_eq!(
                witness.query("own", json!({"ids": [hex_id(&event)]})).len(),
                1
            );
            witness.send(json!(["CLOSE", "own"]));
        }
    }
    drop(left_behind);
    drop(witness);
    page_where(&relay, "切断後に使用量が 0 に戻る", |page| {
        let index = page.value("sabotenic_subscription_index_bytes");
        let memory = page.sum("sabotenic_memory_bytes");
        let gauges = [
            "sabotenic_connections_open",
            "sabotenic_subscriptions_open",
            "sabotenic_subscriptions_registering",
            "sabotenic_syncs_open",
            "sabotenic_write_queue_events",
            "sabotenic_query_queue_jobs",
        ];
        let is_index_empty = index <= MOST_BYTES_OF_EMPTY_INDEXES;
        is_index_empty && memory == index && gauges.iter().all(|gauge| page.value(gauge) == 0.0)
    });
    relay.stop();
}
