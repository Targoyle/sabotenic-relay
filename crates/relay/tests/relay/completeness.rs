use serde_json::{Value, json};

use crate::common::{Client, TestRelay, author, hex_id, note, now};

fn stored(client: &mut Client, filters: &[Value]) -> (usize, Value) {
    let mut request = vec![json!("REQ"), json!("s")];
    request.extend_from_slice(filters);
    client.send(Value::from(request));
    let mut events = 0;
    loop {
        let message = client.recv();
        if message[0] != "EVENT" {
            client.close_subscription("s");
            return (events, message);
        }
        events += 1;
    }
}

fn publish_notes(client: &mut Client, seed: u64, count: u64) -> (Value, u64) {
    let start = now() - 1000;
    for n in 0..count {
        client.publish_accepted(&note(seed, start + n, format!("{n}")));
    }
    (json!(author(&note(seed, 0, ""))), start)
}

fn finished() -> Value {
    json!(["EOSE", "s", ["finish"]])
}

fn has_more() -> Value {
    json!(["EOSE", "s", ["more"]])
}

fn without_hint() -> Value {
    json!(["EOSE", "s"])
}

#[test]
fn 上限で切り詰めた_limit_で止まれば_more_を付け_全件を送れば_finish_を付ける() {
    for query_budget in [1, 4096] {
        let relay = TestRelay::start(|config| {
            config.limits.max_limit = 3;
            config.limits.default_limit = 2;
            config.storage.query_budget = query_budget;
        });
        let mut client = relay.connect();
        let (cut, _) = publish_notes(&mut client, 1, 4);
        let (exact, start) = publish_notes(&mut client, 2, 3);
        for (filter, expected) in [
            (json!({"authors": [cut], "limit": 500}), (3, has_more())),
            (json!({"authors": [cut]}), (2, has_more())),
            (json!({"authors": [exact], "limit": 500}), (3, finished())),
            (json!({"authors": [exact], "limit": 3}), (3, finished())),
            (json!({"authors": [exact]}), (2, has_more())),
            (
                json!({"authors": [exact], "since": start + 1}),
                (2, finished()),
            ),
            (
                json!({"authors": [exact], "until": start, "limit": 1}),
                (1, finished()),
            ),
        ] {
            let got = stored(&mut client, std::slice::from_ref(&filter));
            assert_eq!(got, expected, "{filter}");
        }
    }
}

#[test]
fn until_でさかのぼると_finish_が付くまでに全件を受け取る() {
    let relay = TestRelay::start(|config| {
        config.limits.max_limit = 3;
        config.limits.default_limit = 3;
    });
    let mut client = relay.connect();
    let (author, start) = publish_notes(&mut client, 1, 8);
    let mut ends = Vec::new();
    for until in [start + 7, start + 5, start + 3, start + 1] {
        let filter = json!({"authors": [author], "until": until, "limit": 500});
        ends.push(stored(&mut client, &[filter]));
    }
    let page = |end: Value| (3, end);
    assert_eq!(
        ends,
        [
            page(has_more()),
            page(has_more()),
            page(has_more()),
            (2, finished())
        ]
    );
}

#[test]
fn 何にも一致しない購読には_finish_を付け_limit_が_0_の購読には何も付けない() {
    let relay = TestRelay::start(|_| {});
    let mut client = relay.connect();
    let (author, _) = publish_notes(&mut client, 1, 1);
    let missing = json!({"ids": ["0".repeat(64)]});
    let empty = json!({"kinds": []});
    let unread = json!({"authors": [author], "limit": 0});
    let all = json!({"authors": [author]});
    for (filters, expected) in [
        (vec![missing], (0, finished())),
        (vec![empty.clone()], (0, finished())),
        (vec![empty, all.clone()], (1, finished())),
        (vec![unread.clone()], (0, without_hint())),
        (vec![unread, all], (1, without_hint())),
    ] {
        assert_eq!(stored(&mut client, &filters), expected, "{filters:?}");
    }
}

#[test]
fn 検索を含む購読には何も付けない() {
    let relay = TestRelay::start(|config| {
        config.nips.nip50 = true;
        config.search.memory_mib = 1;
    });
    let mut client = relay.connect();
    let (author, _) = publish_notes(&mut client, 1, 2);
    let all = json!({"authors": [author]});
    for search in ["", "一致しない語"] {
        let search = json!({"search": search, "ids": []});
        assert_eq!(
            stored(&mut client, std::slice::from_ref(&search)),
            (0, without_hint())
        );
        let mixed = stored(&mut client, &[search, all.clone()]);
        assert_eq!(mixed, (2, without_hint()));
    }
    assert_eq!(stored(&mut client, &[all]), (2, finished()));
}

#[test]
fn finish_を付けた購読にも_新しいイベントを配信する() {
    let relay = TestRelay::start(|_| {});
    let mut client = relay.connect();
    let start = now() - 1000;
    let first = note(1, start, "保存済み");
    client.watch_for_delivery_of(&first);
    client.publish_accepted(&first);
    client.wait_for_watched_delivery();
    client.send(json!(["REQ", "s", {"authors": [author(&first)]}]));
    assert_eq!(client.recv()[2]["id"], hex_id(&first));
    assert_eq!(client.recv(), finished());
    let live = note(1, start + 10, "新しい投稿");
    relay.connect().publish_accepted(&live);
    let delivered = client.recv();
    assert_eq!(
        (&delivered[0], &delivered[1]),
        (&json!("EVENT"), &json!("s"))
    );
    assert_eq!(delivered[2]["id"], hex_id(&live));
}
