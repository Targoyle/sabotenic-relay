use sabotenic_proto::signing::SigningKey;
use sabotenic_proto::{Event, KIND_GIFT_WRAP, KIND_VANISH};
use sabotenic_relay::config::{Config, PublicUrl};
use sabotenic_store::{Store, StoreOptions};
use serde_json::{Value, json};

use crate::common::*;
use crate::metrics::{read_metrics, serve_metrics};
use crate::source_limits::{behind_proxy, connect_from};
use crate::sync::{set_of, synchronize};

const PUBLIC_URL: &str = "wss://relay.example/";

fn supporting_vanish(config: &mut Config) {
    config.nips.nip62 = true;
    config.server.public_url = Some(PublicUrl::try_from(PUBLIC_URL.to_owned()).unwrap());
}

fn event_of(seed: u64, created_at: u64, kind: u16, tags: &[[&str; 2]], content: &str) -> Event {
    let tags = tags
        .iter()
        .map(|tag| tag.map(str::to_owned).to_vec())
        .collect();
    SigningKey::from_seed(seed).sign_event(created_at, kind, tags, content)
}

fn request(seed: u64, created_at: u64, relay: &str) -> Event {
    event_of(seed, created_at, KIND_VANISH, &[["relay", relay]], "")
}

fn remaining(client: &mut Client) -> Vec<String> {
    let events = client.query("remaining", json!({"limit": 500}));
    client.send(json!(["CLOSE", "remaining"]));
    let mut ids: Vec<String> = events
        .iter()
        .map(|event| event["id"].as_str().unwrap().to_owned())
        .collect();
    ids.sort_unstable();
    ids
}

fn ids(events: &[&Event]) -> Vec<String> {
    let mut ids: Vec<String> = events.iter().map(|event| hex_id(event)).collect();
    ids.sort_unstable();
    ids
}

#[test]
fn 依頼した公開鍵のイベントを消し_再投稿を拒否し_依頼を購読者へ配信する() {
    for named in [PUBLIC_URL, "wss://RELAY.example:443", "ALL_RELAYS"] {
        let relay = TestRelay::start(supporting_vanish);
        let mut client = relay.connect();
        let (old, newer) = (note(1, now() - 100, "old"), note(1, now(), "newer"));
        let theirs = note(2, now() - 100, "theirs");
        let recipient = author(&old);
        let wrap = |created_at, content| {
            event_of(3, created_at, KIND_GIFT_WRAP, &[["p", &recipient]], content)
        };
        let (old_wrap, late_wrap) = (wrap(now() - 100, "old"), wrap(now() - 90, "late"));
        for event in [&old, &newer, &theirs, &old_wrap] {
            client.publish_accepted(event);
        }
        let mut watcher = relay.connect();
        assert!(watcher.query("live", json!({"kinds": [62]})).is_empty());

        let ask = request(1, now() - 50, named);
        client.publish_accepted(&ask);
        assert_eq!(remaining(&mut client), ids(&[&newer, &theirs, &ask]));
        assert_eq!(watcher.recv()[2]["id"], hex_id(&ask));

        for erased in [&old, &old_wrap] {
            let expected = "blocked: this event was erased by a request to vanish";
            assert_eq!(client.publish(erased), (false, expected.to_owned()));
        }
        let never_seen = note(1, now() - 60, "never seen");
        assert!(!client.publish(&never_seen).0);
        client.publish_accepted(&late_wrap);
        let (accepted, reason) = client.publish(&ask);
        assert!(accepted && reason.starts_with("duplicate: "), "{reason}");
        assert_eq!(
            remaining(&mut client),
            ids(&[&newer, &theirs, &ask, &late_wrap])
        );
        watcher.expect_silence();
    }
}

#[test]
fn このリレーを指さない依頼は拒否し_何も消さない() {
    let relay = TestRelay::start(supporting_vanish);
    let mut client = relay.connect();
    let note = note(1, now() - 100, "kept");
    client.publish_accepted(&note);
    let without_relay = event_of(1, now(), KIND_VANISH, &[["r", PUBLIC_URL]], "");
    for refused in [
        request(1, now(), "wss://other.example/"),
        request(1, now(), "all_relays"),
        without_relay,
    ] {
        let expected =
            "invalid: no relay tag of the request to vanish names this relay or ALL_RELAYS";
        assert_eq!(client.publish(&refused), (false, expected.to_owned()));
    }
    assert_eq!(remaining(&mut client), ids(&[&note]));
}

#[test]
fn 署名が不正な依頼では消えない() {
    let relay = TestRelay::start(supporting_vanish);
    let mut client = relay.connect();
    let note = note(1, now() - 100, "kept");
    client.publish_accepted(&note);
    let mut forged = request(2, now(), "ALL_RELAYS");
    forged.pubkey = note.pubkey;
    let (accepted, reason) = client.publish(&forged);
    assert!(!accepted && reason.starts_with("invalid: "), "{reason}");
    forged = request(1, now(), "ALL_RELAYS");
    forged.sig[0] ^= 1;
    let (accepted, reason) = client.publish(&forged);
    assert!(!accepted && reason.starts_with("invalid: "), "{reason}");
    assert_eq!(remaining(&mut client), ids(&[&note]));
}

#[test]
fn 投稿の制限があっても依頼を受け付け_未来の時刻だけは拒否する() {
    let mut relay = TestRelay::start(supporting_vanish);
    let note = note(1, now() - 5_000, "old");
    relay.connect().publish_accepted(&note);
    relay.adjust(|config| {
        config.limits.allowed_kinds = vec![1];
        config.limits.max_content_length = 3;
        config.limits.refuse_data_urls = true;
        config.limits.created_at_past_secs = 60;
        config.limits.created_at_future_secs = 0;
        config.nips.nip13 = true;
        config.limits.min_pow_difficulty = 200;
    });
    relay.restart();
    let mut client = relay.connect();
    let content = format!("data:image/png;base64,{}", "A".repeat(100));
    let ask = |created_at| {
        let tags = [["relay", "ALL_RELAYS"]];
        event_of(1, created_at, KIND_VANISH, &tags, &content)
    };
    let (accepted, reason) = client.publish(&ask(now() + 5_000));
    assert!(!accepted && reason.starts_with("invalid: "), "{reason}");
    assert_eq!(remaining(&mut client), ids(&[&note]));
    let accepted = ask(now() - 4_000);
    client.publish_accepted(&accepted);
    assert_eq!(remaining(&mut client), ids(&[&accepted]));
}

#[test]
fn 投稿に認証が必要でも_認証していない接続からの依頼を受け付ける() {
    let mut relay = TestRelay::start(supporting_vanish);
    let note = note(1, now() - 100, "old");
    relay.connect().publish_accepted(&note);
    relay.adjust(|config| {
        config.nips.nip42 = true;
        config.auth.required_to_write = true;
    });
    relay.restart();
    let connect = |relay: &TestRelay| {
        let mut client = relay.connect();
        assert_eq!(client.recv()[0], "AUTH");
        client
    };
    let mut client = connect(&relay);
    let ask = request(1, now(), PUBLIC_URL);
    client.publish_accepted(&ask);
    assert_eq!(remaining(&mut client), ids(&[&ask]));

    relay.adjust(|config| config.nips.nip62 = false);
    relay.restart();
    let mut client = connect(&relay);
    let (accepted, reason) = client.publish(&request(1, now() + 1, PUBLIC_URL));
    assert!(
        !accepted && reason.starts_with("auth-required: "),
        "{reason}"
    );
}

#[test]
fn 続けて送った投稿と依頼を届いた順に適用する() {
    let relay = TestRelay::start(supporting_vanish);
    let mut client = relay.connect();
    let at = now() - 10;
    let events = [
        note(1, at, "before"),
        note(2, at, "theirs"),
        request(1, at, PUBLIC_URL),
        note(1, at, "after"),
        note(1, at + 1, "newer"),
        request(2, at - 1, PUBLIC_URL),
    ];
    for event in &events {
        client.send_text(event_message(event));
    }
    for (event, expected) in events.iter().zip([true, true, true, false, true, true]) {
        let ok = client.recv();
        assert_eq!((&ok[1], &ok[2]), (&json!(hex_id(event)), &json!(expected)));
    }
    let [_, theirs, first, _, newer, second] = &events;
    assert_eq!(remaining(&mut client), ids(&[theirs, first, newer, second]));
}

#[test]
fn 無効な間は依頼を保存するだけで_有効にしてから再送すると適用する() {
    let mut relay = TestRelay::start(|_| {});
    let note = note(1, now() - 100, "old");
    let ask = request(1, now(), PUBLIC_URL);
    let mut client = relay.connect();
    client.publish_accepted(&note);
    client.publish_accepted(&ask);
    assert_eq!(remaining(&mut client), ids(&[&note, &ask]));

    relay.adjust(supporting_vanish);
    relay.restart();
    let mut client = relay.connect();
    assert_eq!(remaining(&mut client), ids(&[&note, &ask]));
    client.publish_accepted(&ask);
    assert_eq!(remaining(&mut client), ids(&[&ask]));

    relay.adjust(|config| config.nips.nip62 = false);
    relay.restart();
    let mut client = relay.connect();
    let (accepted, reason) = client.publish(&note);
    assert!(!accepted && reason.starts_with("blocked: "), "{reason}");
}

#[test]
fn 記録の上限に達すると_消すものが無い公開鍵の依頼だけを拒否する() {
    let relay = TestRelay::start(|config| {
        supporting_vanish(config);
        config.storage.max_vanish_marks = 0;
    });
    let mut client = relay.connect();
    client.publish_accepted(&note(1, now() - 100, "old"));
    let refusal = "error: the relay cannot keep more requests to vanish";
    let without_events = request(2, now(), PUBLIC_URL);
    assert_eq!(client.publish(&without_events), (false, refusal.to_owned()));
    let ask = request(1, now(), PUBLIC_URL);
    client.publish_accepted(&ask);
    assert_eq!(remaining(&mut client), ids(&[&ask]));
}

#[test]
fn 消去依頼の結果と_消去にかかわる拒否の理由を_計測値に数える() {
    let relay = TestRelay::start(|config| {
        supporting_vanish(config);
        serve_metrics(config);
        config.storage.max_vanish_marks = 0;
    });
    let mut client = relay.connect();
    let old = note(1, now() - 100, "old");
    client.publish_accepted(&old);
    client.publish_accepted(&request(1, now(), PUBLIC_URL));
    for refused in [
        old,
        request(2, now(), PUBLIC_URL),
        request(1, now(), "wss://other.example/"),
    ] {
        assert!(!client.publish(&refused).0);
    }
    let page = read_metrics(&relay);
    for (result, count) in [("stored", 2.0), ("refused", 3.0)] {
        assert_eq!(page.labeled("sabotenic_events_total", result), count);
    }
    for reason in ["vanished", "vanish_limit", "not_for_this_relay"] {
        let refused = page.labeled("sabotenic_events_refused_total", reason);
        assert_eq!(refused, 1.0, "{reason}");
    }
    assert_eq!(page.value("sabotenic_commit_events_total"), 4.0);
    assert_eq!(page.value("sabotenic_event_ok_seconds_count"), 4.0);
    assert_eq!(page.value("sabotenic_write_queue_events"), 0.0);
}

#[test]
fn 記録の上限で拒否した依頼も_接続元の書き込みコストに数える() {
    let relay = TestRelay::start(|config| {
        supporting_vanish(config);
        config.storage.max_vanish_marks = 0;
        config.limits.write_cost_per_sec_per_ip = 1;
        config.limits.write_cost_burst_per_ip = 2_500;
    });
    let mut client = relay.connect();
    let reasons = [1, 2, 3].map(|seed| client.publish(&request(seed, now(), PUBLIC_URL)).1);
    let prefixes = reasons.each_ref().map(|reason| reason.split(' ').next());
    assert_eq!(
        prefixes,
        [Some("error:"), Some("error:"), Some("rate-limited:")]
    );
}

#[test]
fn 依頼にも投稿のレート制限を適用する() {
    let relay = TestRelay::start(|config| {
        supporting_vanish(config);
        config.limits.event_rate_per_sec = 1;
        config.limits.event_burst = 1;
    });
    let mut client = relay.connect();
    client.publish_accepted(&request(1, now(), PUBLIC_URL));
    let (accepted, reason) = client.publish(&request(2, now(), PUBLIC_URL));
    assert!(
        !accepted && reason.starts_with("rate-limited: "),
        "{reason}"
    );
}

#[test]
fn 空きが少なく投稿を拒否されている接続元からも依頼を受け付け_消去が進むと投稿できる() {
    let relay = TestRelay::start(|config| {
        supporting_vanish(config);
        behind_proxy(config);
    });
    let mut client = connect_from(&relay, "192.0.2.1");
    let large = |n: usize| note(1, now() - 100, format!("{n}-{}", "x".repeat(120 * 1024)));
    assert!((0..1000).any(|n| !client.publish(&large(n)).0));
    let short = note(1, now(), "short");
    let (is_accepted, reason) = client.publish(&short);
    assert!(
        !is_accepted && reason.contains("low on storage space"),
        "{reason}"
    );

    let ask = request(1, now() - 50, "ALL_RELAYS");
    client.publish_accepted(&ask);
    wait_until("消去が進んで空きが戻る", || {
        client.publish(&short).0
    });
    assert_eq!(remaining(&mut client), ids(&[&short, &ask]));
}

fn stored_and_unfinished(relay: &TestRelay) -> (u64, u64) {
    let options = StoreOptions::new(16 << 20);
    let store = Store::open(relay.folder().join("db"), &options).unwrap();
    let stats = store.stats().unwrap();
    (stats.events, stats.vanishing)
}

fn assert_only_visible(client: &mut Client, visible: &[&Event]) {
    let count = |client: &mut Client, filter: Value| {
        client.send(json!(["COUNT", "count", filter]));
        client.recv()[2]["count"].as_u64().unwrap()
    };
    for filter in [json!({"limit": 500}), json!({"kinds": [1, 62, 1059]})] {
        let found = client.query("found", filter.clone());
        client.send(json!(["CLOSE", "found"]));
        assert_eq!(found.len(), visible.len(), "{filter}");
        assert_eq!(count(client, filter), visible.len() as u64);
    }
    let differences = synchronize(client, "sync", &json!({}), &set_of([]), 60_000);
    assert_eq!(differences.need.len(), visible.len());
    assert!(
        client
            .query("search", json!({"search": "サボテン"}))
            .is_empty()
    );
    client.send(json!(["CLOSE", "search"]));
    assert_eq!(remaining(client), ids(visible));
}

#[test]
fn 消去の途中のイベントはどの方法でも読めず_再起動すると続きから消す() {
    const MINE: u64 = 300;
    let mut relay = TestRelay::start(|config| {
        supporting_vanish(config);
        config.nips.nip45 = true;
        config.nips.nip50 = true;
        config.nips.nip77 = true;
        config.search.memory_mib = 1;
    });
    let mut client = relay.connect();
    let start = now() - 10_000;
    let theirs = note(2, start, "theirs");
    let recipient = author(&note(1, start, ""));
    client.publish_accepted(&theirs);
    for n in 0..MINE {
        client.publish_accepted(&note(1, start + n, format!("サボテン {n}")));
    }
    let wrap = event_of(3, start, KIND_GIFT_WRAP, &[["p", &recipient]], "");
    client.publish_accepted(&wrap);
    wait_until("検索できる", || {
        let found = client.query("search", json!({"search": "サボテン", "limit": 500}));
        client.send(json!(["CLOSE", "search"]));
        found.len() as u64 == MINE
    });
    drop(client);
    relay.stop();
    relay.adjust(|config| config.storage.write_budget = 1);
    relay.restart();

    let mut client = relay.connect();
    let ask = request(1, now(), "ALL_RELAYS");
    client.publish_accepted(&ask);
    assert_only_visible(&mut client, &[&theirs, &ask]);
    drop(client);
    relay.stop();
    let (stored, unfinished) = stored_and_unfinished(&relay);
    assert!(stored > 2, "{stored}");
    assert_eq!(unfinished, 1);

    relay.restart();
    let mut client = relay.connect();
    assert_only_visible(&mut client, &[&theirs, &ask]);
    drop(client);
    wait_until("続きから消し終える", || {
        relay.stop();
        let left = stored_and_unfinished(&relay);
        relay.adjust(|config| config.storage.write_budget = 128);
        relay.restart();
        std::thread::sleep(std::time::Duration::from_millis(200));
        left == (2, 0)
    });
    assert_only_visible(&mut relay.connect(), &[&theirs, &ask]);
}

#[test]
fn 保存しない_kind_は_消すイベントが無いため依頼以前の時刻でも配信する() {
    const EPHEMERAL: u16 = 20_001;
    let relay = TestRelay::start(supporting_vanish);
    let mut client = relay.connect();
    client.publish_accepted(&request(1, now(), "ALL_RELAYS"));
    let mut watcher = relay.connect();
    assert!(
        watcher
            .query("live", json!({"kinds": [EPHEMERAL]}))
            .is_empty()
    );
    let old = event_of(1, now() - 100, EPHEMERAL, &[], "");
    client.publish_accepted(&old);
    assert_eq!(watcher.recv()[2]["id"], hex_id(&old));
}
