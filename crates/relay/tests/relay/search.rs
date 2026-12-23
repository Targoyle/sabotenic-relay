use std::path::PathBuf;

use sabotenic_proto::signing::SigningKey;
use sabotenic_relay::config::Config;
use serde_json::{Value, json};

use crate::common::*;

fn with_search(config: &mut Config) {
    config.nips.nip50 = true;
    config.search.memory_mib = 1;
}

fn found(client: &mut Client, filter: Value) -> Vec<String> {
    let events = client.query("found", filter);
    client.send(json!(["CLOSE", "found"]));
    let content = |event: &Value| event["content"].as_str().unwrap().to_owned();
    events.iter().map(content).collect()
}

fn wait_until_found(client: &mut Client, filter: &Value, expected: &[&str]) {
    let mut last = Vec::new();
    wait_until(
        &format!("{filter} で {expected:?} が見つかる"),
        || {
            last = found(client, filter.clone());
            last == expected
        },
    );
}

fn publish_notes(client: &mut Client, contents: &[&str]) -> u64 {
    let start = now() - 1000;
    for (created_at, content) in (start..).zip(contents) {
        client.publish_accepted(&note(1, created_at, *content));
    }
    start
}

#[test]
fn 有効にすると_保存したイベントを検索できる() {
    let relay = TestRelay::start(with_search);
    let mut client = relay.connect();
    publish_notes(
        &mut client,
        &["サボテンを育てる", "relay を書く", "サボテンの花"],
    );
    let cactus = json!({"search": "サボテン"});
    wait_until_found(&mut client, &cactus, &["サボテンの花", "サボテンを育てる"]);
    assert_eq!(
        found(&mut client, json!({"search": "サボテン 花"})),
        ["サボテンの花"]
    );
    assert_eq!(
        found(&mut client, json!({"search": "RELAY"})),
        ["relay を書く"]
    );
    assert!(found(&mut client, json!({"search": "見つからない語"})).is_empty());
}

#[test]
fn 無効なら_search_を含む要求を拒否する() {
    let relay = TestRelay::start(|_| {});
    let mut client = relay.connect();
    client.publish_accepted(&note(1, now(), "サボテン"));
    for label in ["REQ", "COUNT"] {
        client.send(json!([label, "s", {"search": "サボテン"}]));
        assert_eq!(
            client.recv(),
            json!(["CLOSED", "s", "unsupported: filter contains `search`"])
        );
    }
}

#[test]
fn 全角と半角と_濁点の結合の違いを越えて見つかる() {
    let relay = TestRelay::start(with_search);
    let mut client = relay.connect();
    publish_notes(
        &mut client,
        &[
            "ﾊﾞｰｶﾞｰとＮｏｓｔｒ",
            "ハ\u{3099}ーカ\u{3099}ーと nostr",
            "バーガーと NOSTR",
        ],
    );
    let all = [
        "バーガーと NOSTR",
        "ハ\u{3099}ーカ\u{3099}ーと nostr",
        "ﾊﾞｰｶﾞｰとＮｏｓｔｒ",
    ];
    for text in [
        "バーガー nostr",
        "ﾊﾞｰｶﾞｰ　ｎｏｓｔｒ",
        "ハ\u{3099}ーカ\u{3099}ー Nostr",
    ] {
        wait_until_found(&mut client, &json!({"search": text}), &all);
    }
}

#[test]
fn ほかの条件と_件数の上限を_保存の新しい順に当てはめる() {
    let relay = TestRelay::start(with_search);
    let mut client = relay.connect();
    let start = now() - 1000;
    let tag = |value: &str| vec![vec!["t".to_owned(), value.to_owned()]];
    for (seed, created_at, kind, tags, content) in [
        (1, start + 40, 1, tag("plant"), "サボテン 1"),
        (2, start + 30, 1, tag("plant"), "サボテン 2"),
        (1, start + 20, 7, tag("plant"), "サボテン 3"),
        (1, start + 10, 1, tag("other"), "サボテン 4"),
    ] {
        let event = SigningKey::from_seed(seed).sign_event(created_at, kind, tags, content);
        client.publish_accepted(&event);
    }
    let mut article = |created_at, content: &str| {
        let tags = vec![vec!["d".to_owned(), "article".to_owned()]];
        let event = SigningKey::from_seed(1).sign_event(created_at, 30023, tags, content);
        client.publish_accepted(&event);
        event
    };
    article(start, "サボテンの古い記事");
    let newer = article(start + 1, "サボテンの記事");

    let all = ["サボテンの記事", "サボテン 4", "サボテン 2", "サボテン 1"];
    wait_until_found(&mut client, &json!({"search": "サボテン"}), &all);
    let author = author(&newer);
    for (conditions, expected) in [
        (json!({"limit": 2}), &["サボテンの記事", "サボテン 4"][..]),
        (
            json!({"kinds": [1], "limit": 2}),
            &["サボテン 4", "サボテン 2"],
        ),
        (json!({"kinds": [7]}), &[]),
        (json!({"kinds": [7, 30023]}), &["サボテンの記事"]),
        (
            json!({"authors": [author], "kinds": [1]}),
            &["サボテン 4", "サボテン 1"],
        ),
        (json!({"#t": ["plant"]}), &["サボテン 2", "サボテン 1"]),
        (json!({"since": start + 30}), &["サボテン 2", "サボテン 1"]),
        (json!({"until": start + 1}), &["サボテンの記事"]),
        (json!({"ids": [hex_id(&newer)]}), &["サボテンの記事"]),
    ] {
        let mut filter = conditions;
        filter["search"] = json!("サボテン");
        assert_eq!(found(&mut client, filter.clone()), expected, "{filter}");
    }

    let target = vec![vec!["e".to_owned(), hex_id(&newer)]];
    client.publish_accepted(&SigningKey::from_seed(1).sign_event(now(), 5, target, ""));
    assert_eq!(found(&mut client, json!({"search": "サボテン"})), all[1..]);
}

#[test]
fn 期限を過ぎたイベントは見つからない() {
    let relay = TestRelay::start(with_search);
    let mut client = relay.connect();
    let expires_at = now() + 2;
    let tags = vec![vec!["expiration".to_owned(), expires_at.to_string()]];
    let event = SigningKey::from_seed(1).sign_event(now(), 1, tags, "短い命のサボテン");
    client.publish_accepted(&event);
    let filter = json!({"search": "サボテン"});
    wait_until_found(&mut client, &filter, &["短い命のサボテン"]);
    wait_until_found(&mut client, &filter, &[]);
    assert!(now() >= expires_at);
}

#[test]
fn 検索のフィルターは新しいイベントを配信せず_ほかのフィルターは配信する() {
    let relay = TestRelay::start(with_search);
    let mut client = relay.connect();
    let start = now() - 1000;
    client.publish_accepted(&note(1, start, "前からあるサボテン"));
    let search = json!({"search": "サボテン"});
    wait_until_found(&mut client, &search, &["前からあるサボテン"]);

    let from_second = json!({"authors": [author(&note(2, 0, ""))]});
    client.send(json!(["REQ", "only", search]));
    assert_eq!(client.recv()[0], "EVENT");
    assert_eq!(client.recv(), json!(["EOSE", "only"]));
    client.send(json!(["REQ", "mixed", search, from_second]));
    assert_eq!(client.recv()[0], "EVENT");
    assert_eq!(client.recv(), json!(["EOSE", "mixed"]));

    let mut publisher = relay.connect();
    publisher.publish_accepted(&note(1, start + 1, "新しいサボテン"));
    client.expect_silence();
    publisher.publish_accepted(&note(2, start + 2, "2 人目のサボテン"));
    let delivered = client.recv();
    assert_eq!(delivered[1], "mixed");
    assert_eq!(delivered[2]["content"], "2 人目のサボテン");
    client.expect_silence();

    let everything = ["2 人目のサボテン", "新しいサボテン", "前からあるサボテン"];
    wait_until_found(&mut client, &search, &everything);
    client.send(json!(["REQ", "mixed", search, from_second]));
    let mut events: Vec<String> = Vec::new();
    loop {
        let message = client.recv();
        match message[0].as_str().unwrap() {
            "EVENT" => events.push(message[2]["content"].as_str().unwrap().to_owned()),
            _ => break assert_eq!(message, json!(["EOSE", "mixed"])),
        }
    }
    assert_eq!(events, everything);
}

#[test]
fn 新しいイベントだけを求める検索は_配信できないため_closed_で拒否する() {
    let relay = TestRelay::start(with_search);
    let mut client = relay.connect();
    let new_only = json!({"search": "サボテン", "limit": 0});
    let notes = json!({"kinds": [1], "limit": 0});
    for filters in [
        vec![new_only.clone()],
        vec![json!({"search": "", "limit": 0})],
        vec![notes.clone(), new_only],
    ] {
        assert!(client.query("s", notes.clone()).is_empty());
        let request = [vec![json!("REQ"), json!("s")], filters].concat();
        client.send(Value::from(request));
        assert_eq!(
            client.recv(),
            json!([
                "CLOSED",
                "s",
                "unsupported: `search` returns stored events only, so it cannot be combined with `limit` 0"
            ])
        );
    }
    relay
        .connect()
        .publish_accepted(&note(1, now(), "新しいサボテン"));
    client.expect_silence();
    let stored = json!({"search": "サボテン", "limit": 1});
    wait_until_found(&mut client, &stored, &["新しいサボテン"]);
}

#[test]
fn 語の無い検索は_検索の条件が無いものとして_対象の_kind_から返す() {
    let relay = TestRelay::start(with_search);
    let mut client = relay.connect();
    let start = now() - 1000;
    client.publish_accepted(&note(1, start, "1 件目"));
    client.publish_accepted(&SigningKey::from_seed(1).sign_event(start + 1, 7, vec![], "+"));
    for text in [
        "",
        " \u{3000}\n",
        "include:spam",
        "language:ja domain:relay.example",
    ] {
        assert_eq!(
            found(&mut client, json!({"search": text})),
            ["1 件目"],
            "{text:?}"
        );
    }
    client.send(json!(["REQ", "s", {"search": ""}]));
    assert_eq!(client.recv()[0], "EVENT");
    assert_eq!(client.recv(), json!(["EOSE", "s"]));
    client.publish_accepted(&note(1, start + 2, "2 件目"));
    client.expect_silence();
}

#[test]
fn 知らない拡張は無視して_残りの語で探す() {
    let relay = TestRelay::start(with_search);
    let mut client = relay.connect();
    publish_notes(&mut client, &["サボテン", "バラ"]);
    let filter = json!({"search": "language:ja サボテン sentiment:positive"});
    wait_until_found(&mut client, &filter, &["サボテン"]);
}

#[test]
fn count_要求と長すぎる検索と非文字列検索を拒否する() {
    let relay = TestRelay::start(|config| {
        with_search(config);
        config.search.max_query_bytes = 9;
    });
    let mut client = relay.connect();
    client.publish_accepted(&note(1, now(), "三文字"));
    wait_until_found(&mut client, &json!({"search": "三文字"}), &["三文字"]);
    for (message, reason) in [
        (
            json!(["COUNT", "s", {"kinds": [1]}, {"search": "x"}]),
            "unsupported: COUNT cannot be combined with `search`",
        ),
        (
            json!(["REQ", "s", {"search": "三文字x"}]),
            "invalid: filter has a `search` longer than 9 bytes",
        ),
        (
            json!(["REQ", "s", {"search": ["x"]}]),
            "invalid: filter has an invalid `search`",
        ),
    ] {
        client.send(message.clone());
        assert_eq!(client.recv(), json!(["CLOSED", "s", reason]), "{message}");
    }
    client.send(json!(["COUNT", "s", {"kinds": [1]}]));
    assert_eq!(client.recv(), json!(["COUNT", "s", {"count": 1}]));
}

#[test]
fn 候補数上限では_eose_を返し_コスト上限では_closed_で閉じる() {
    let mut relay = TestRelay::start(|config| {
        with_search(config);
        config.search.max_candidates = 3;
    });
    let mut client = relay.connect();
    let start = publish_notes(&mut client, &["猫 1", "猫 2", "猫 3", "猫 4", "猫 5"]);
    let cats = json!({"search": "猫"});
    wait_until_found(&mut client, &cats, &["猫 5", "猫 4", "猫 3"]);
    let old_ones = json!({"search": "猫", "until": start + 2});
    wait_until_found(&mut client, &old_ones, &["猫 3"]);

    relay.stop();
    relay.adjust(|config| {
        config.storage.max_query_effort = 1;
        config.storage.query_budget = 1;
    });
    relay.restart();
    let mut client = relay.connect();
    wait_until(
        "インデックスに候補があればコスト上限で閉じる",
        || {
            client.send(json!(["REQ", "s", cats]));
            let last = client.recv();
            assert_eq!(last[1], "s", "{last}");
            last[0] == "CLOSED" && last[2].as_str().unwrap().starts_with("error: ")
        },
    );
}

fn segment_files(relay: &TestRelay) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(relay.folder().join("db/search")) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "segment"))
        .collect();
    paths.sort();
    paths
}

#[test]
fn 後から有効化しても再起動してもセグメント破損後も検索できる() {
    let mut relay = TestRelay::start(|_| {});
    let mut client = relay.connect();
    publish_notes(&mut client, &["サボテン 1", "バラ 2"]);
    relay.stop();
    relay.adjust(with_search);
    relay.restart();
    let mut client = relay.connect();
    let cactus = json!({"search": "サボテン"});
    wait_until_found(&mut client, &cactus, &["サボテン 1"]);
    client.publish_accepted(&note(1, now(), "サボテン 3"));
    wait_until_found(&mut client, &cactus, &["サボテン 3", "サボテン 1"]);

    relay.restart();
    let mut client = relay.connect();
    wait_until_found(&mut client, &cactus, &["サボテン 3", "サボテン 1"]);
    wait_until("セグメントが 2 つ書き出される", || {
        segment_files(&relay).len() == 2
    });
    relay.stop();

    let segments = segment_files(&relay);
    let whole = std::fs::read(&segments[0]).unwrap();
    let mut broken = whole.clone();
    broken[whole.len() / 2] ^= 1;
    std::fs::write(&segments[0], &broken).unwrap();
    let half_written = segments[1].with_extension("segment.unfinished");
    std::fs::write(&half_written, &whole[..whole.len() / 2]).unwrap();

    relay.restart();
    let mut client = relay.connect();
    wait_until_found(&mut client, &cactus, &["サボテン 3", "サボテン 1"]);
    relay.stop();
    assert_eq!(segment_files(&relay), segments);
    assert_eq!(std::fs::read(&segments[0]).unwrap(), whole);
    assert!(!half_written.exists());
}

#[test]
fn 検索インデックスのディレクトリが使えなければ起動しない() {
    let dir = temporary_dir();
    let mut config = small_config(dir.path());
    with_search(&mut config);
    config.search.path = dir.path().join("file");
    std::fs::write(&config.search.path, b"").unwrap();
    let error = sabotenic_relay::Relay::start(config).unwrap_err();
    assert!(error.to_string().contains("search index folder"), "{error}");
}
