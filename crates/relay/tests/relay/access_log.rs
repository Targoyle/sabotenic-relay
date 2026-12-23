use std::net::IpAddr;
use std::path::Path;

use sabotenic_geoip::CountryCode;
use sabotenic_proto::Event;
use sabotenic_proto::signing::SigningKey;
use sabotenic_relay::config::{Config, PublicUrl};
use sabotenic_relay::{Relay, StartError};
use serde_json::{Value, json};

use crate::common::{
    Client, TestRelay, author, event_message, hex_id, note, now, small_config, temporary_dir,
};
use crate::metrics::{read_metrics, serve_metrics};

const FOLDER: &str = "log/access";
const SECRET: &str = "do not record this text";
const MISSING: Value = Value::Null;

fn start(adjust: impl FnOnce(&mut Config)) -> TestRelay {
    TestRelay::start(|config| {
        config.access_log.enabled = true;
        config.access_log.dir = config.storage.path.with_file_name(FOLDER);
        adjust(config);
    })
}

fn behind_proxy(config: &mut Config) {
    config.server.client_ip_header = "x-real-ip".to_owned();
    config.server.trusted_proxies = vec![IpAddr::from([127, 0, 0, 1])];
}

fn text_in(folder: &Path) -> String {
    let mut paths: Vec<_> = std::fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    paths.sort();
    let texts = paths
        .iter()
        .map(|path| std::fs::read_to_string(path).unwrap());
    texts.collect()
}

fn stop_and_read(mut relay: TestRelay) -> Vec<Value> {
    relay.stop();
    let text = text_in(&relay.folder().join(FOLDER));
    assert!(!text.contains(SECRET), "{text}");
    let lines: Vec<Value> = text
        .split_terminator('\n')
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    for line in &lines {
        let time = line["t"].as_str().unwrap();
        assert_eq!((time.len(), &time[..2], &time[23..]), (24, "20", "Z"));
    }
    lines
}

fn of_kind<'l>(lines: &'l [Value], kind: &str) -> Vec<&'l Value> {
    lines.iter().filter(|line| line["e"] == kind).collect()
}

fn fields<'l, const N: usize>(line: &'l Value, names: [&str; N]) -> [&'l Value; N] {
    names.map(|name| &line[name])
}

fn close(mut client: Client) {
    client.socket.close(None).unwrap();
    client.wait_for_close();
}

fn send_and_expect_refusal(client: &mut Client, message: String) {
    client.send_text(message);
    let ok = client.recv();
    assert_eq!((&ok[0], &ok[2]), (&json!("OK"), &json!(false)), "{ok}");
}

#[test]
fn 要求と接続と投稿を_接続元と一緒に記録する() {
    let relay = start(|config| config.limits.max_content_length = 100);
    let information = relay.http(
        "GET /?token=1 HTTP/1.1\r\nHost: relay.example\r\nAccept: application/nostr+json\r\n\
         User-Agent: tester \"1\"\r\n\r\n",
    );
    assert!(information.starts_with("HTTP/1.1 200 "), "{information}");
    assert!(relay.http("nonsense\r\n\r\n").starts_with("HTTP/1.1 400 "));

    let stored = note(1, now(), SECRET);
    let too_long = note(2, now(), SECRET.repeat(10));
    let ephemeral = SigningKey::from_seed(3).sign_event(now(), 20_001, vec![], SECRET);
    let wrong_id = Event {
        content: format!("{SECRET}!"),
        ..note(4, now(), SECRET)
    };
    let wrong_signature = Event {
        sig: stored.sig,
        ..note(5, now(), SECRET)
    };
    let unreadable = "ab".repeat(32);

    let mut client = relay
        .try_connect_with(&[("Origin", "https://client.example"), ("User-Agent", "app")])
        .unwrap_or_else(|status| panic!("接続できない（{status}）"));
    client.publish_accepted(&stored);
    assert!(client.publish(&stored).0);
    assert!(client.publish(&ephemeral).0);
    for refused in [&too_long, &wrong_id, &wrong_signature] {
        assert!(!client.publish(refused).0);
    }
    send_and_expect_refusal(
        &mut client,
        format!("[\"EVENT\",{{\"id\":\"{unreadable}\",\"content\":\"{SECRET}\"}}]"),
    );
    send_and_expect_refusal(
        &mut client,
        format!("[\"AUTH\",{{\"id\":\"{unreadable}\"}}]"),
    );
    client.send(json!(["COUNT", "c", {"kinds": [1]}]));
    assert_eq!(client.recv()[0], "COUNT");
    assert_eq!(client.query("s", json!({"kinds": [1]})).len(), 1);
    close(client);

    let lines = stop_and_read(relay);
    assert!(lines.iter().all(|line| line["src"] == "127.0.0.1"));
    assert!(of_kind(&lines, "query").is_empty());
    assert!(of_kind(&lines, "dropped").is_empty());

    let http = of_kind(&lines, "http");
    let names = ["method", "path", "status", "ua", "origin", "country"];
    assert_eq!(http.len(), 2);
    assert_eq!(
        fields(http[0], names),
        [
            &json!("GET"),
            &json!("/"),
            &json!(200),
            &json!("tester \"1\""),
            &MISSING,
            &MISSING
        ]
    );
    assert_eq!(
        fields(http[1], names),
        [
            &MISSING,
            &MISSING,
            &json!(400),
            &MISSING,
            &MISSING,
            &MISSING
        ]
    );

    let (open, end) = (of_kind(&lines, "open"), of_kind(&lines, "close"));
    assert_eq!((open.len(), end.len()), (1, 1));
    assert_eq!(
        fields(open[0], ["path", "ua", "origin"]),
        [&json!("/"), &json!("app"), &json!("https://client.example")]
    );
    assert_eq!(
        fields(end[0], ["reason", "events", "queries"]),
        [&json!("closed"), &json!(7), &json!(2)]
    );
    assert!(end[0]["secs"].as_u64().unwrap() < 60);

    let of_connection = ["conn", "worker"];
    let events = of_kind(&lines, "event");
    for line in events.iter().chain(&end) {
        assert_eq!(fields(line, of_connection), fields(open[0], of_connection));
    }
    let mut events: Vec<_> = events
        .into_iter()
        .map(|line| fields(line, ["id", "pubkey", "kind", "result", "reason"]).map(Clone::clone))
        .collect();
    let expected = |event: &Event, result: &str, reason: Value| {
        [
            json!(hex_id(event)),
            json!(author(event)),
            json!(event.kind),
            json!(result),
            reason,
        ]
    };
    let mut all = vec![
        expected(&stored, "stored", MISSING),
        expected(&stored, "duplicate", MISSING),
        expected(&ephemeral, "broadcast", MISSING),
        expected(&too_long, "refused", json!("content_too_long")),
        expected(&wrong_id, "refused", json!("id_mismatch")),
        expected(&wrong_signature, "refused", json!("invalid_signature")),
        [
            json!(unreadable),
            MISSING,
            MISSING,
            json!("refused"),
            json!("malformed"),
        ],
    ];
    let as_text = |line: &[Value; 5]| json!(line).to_string();
    events.sort_by_key(as_text);
    all.sort_by_key(as_text);
    assert_eq!(events, all);
}

#[test]
fn クエリは設定有効時のみ内容を除いて記録する() {
    let relay = start(|config| config.access_log.queries = true);
    let mut client = relay.connect();
    client.query("line\nbreak", json!({"#t": [SECRET]}));
    client.send(json!(["COUNT", "c", {"kinds": [1]}, {"kinds": [2]}]));
    assert_eq!(client.recv()[0], "COUNT");
    client.send(json!(["REQ", "bad", {"kinds": "x"}]));
    assert_eq!(client.recv()[0], "CLOSED");
    client.send(json!(["CLOSE", "line\nbreak"]));
    close(client);

    let lines = stop_and_read(relay);
    let queries: Vec<_> = of_kind(&lines, "query")
        .into_iter()
        .map(|line| {
            assert_eq!(line["src"], "127.0.0.1");
            json!(fields(line, ["verb", "sub", "filters"]))
        })
        .collect();
    assert_eq!(
        queries,
        [
            json!(["REQ", "line\nbreak", 1]),
            json!(["COUNT", "c", 2]),
            json!(["REQ", "bad", null]),
            json!(["CLOSE", "line\nbreak", null]),
        ]
    );
    assert_eq!(of_kind(&lines, "close")[0]["queries"], 3);
}

#[test]
fn 接続元_1_つが書ける行数は上限に収まり_省略した件数と保存したイベントは残る() {
    const CLOSES: u64 = 2000;
    let relay = start(|config| {
        config.access_log.queries = true;
        config.access_log.line_rate_per_sec_per_ip = 1;
        config.access_log.line_burst_per_ip = 50;
        serve_metrics(config);
    });
    let mut client = relay.connect();
    for _ in 0..CLOSES {
        client.send(json!(["CLOSE", "s"]));
    }
    client.publish_accepted(&note(1, now(), SECRET));
    close(client);
    let omitted_in_metrics = read_metrics(&relay).value("sabotenic_access_log_omitted_lines_total");

    let lines = stop_and_read(relay);
    let written = u64::try_from(of_kind(&lines, "query").len()).unwrap();
    assert!((50..200).contains(&written), "{written}");
    let omitted = of_kind(&lines, "omitted");
    let counts: Option<u64> = omitted.iter().map(|line| line["count"].as_u64()).sum();
    assert_eq!(counts, Some(CLOSES - written));
    assert_eq!(omitted_in_metrics, (CLOSES - written) as f64);
    assert!(omitted.len() < 10, "{omitted:?}");
    for line in omitted {
        assert_eq!(line["src"], "127.0.0.1");
        let [from, to] = fields(line, ["from", "to"]).map(|time| time.as_str().unwrap());
        assert!((from.len(), to.len()) == (24, 24) && from <= to, "{line}");
    }
    for kind in ["open", "event", "close"] {
        assert_eq!(of_kind(&lines, kind).len(), 1, "{kind}");
    }
    assert!(of_kind(&lines, "dropped").is_empty());
}

#[test]
fn 信頼するリバースプロキシ配下ではヘッダーのアドレスと国を記録する() {
    let relay = start(|config| {
        behind_proxy(config);
        config.access.allowed_countries = vec![CountryCode::from_letters(b"JP").unwrap()];
        config.access.country_header = "x-country".to_owned();
    });
    let connect = |address: &str, country: &str| {
        relay.try_connect_with(&[("X-Real-IP", address), ("X-Country", country)])
    };
    let event = note(1, now(), SECRET);
    let mut client = connect("192.0.2.1", "JP").unwrap_or_else(|status| panic!("{status}"));
    client.publish_accepted(&event);
    close(client);
    assert_eq!(connect("2001:db8::1", "US").err(), Some(403));
    assert_eq!(relay.try_connect_with(&[]).err(), Some(400));

    let lines = stop_and_read(relay);
    let summary: Vec<_> = lines
        .iter()
        .map(|line| json!(fields(line, ["e", "src", "country", "status", "id"])))
        .collect();
    for expected in [
        json!(["open", "192.0.2.1", "JP", null, null]),
        json!(["event", "192.0.2.1", null, null, hex_id(&event)]),
        json!(["close", "192.0.2.1", null, null, null]),
        json!(["http", "2001:db8::1", "US", 403, null]),
        json!(["http", "127.0.0.1", null, 400, null]),
    ] {
        assert!(summary.contains(&expected), "{expected} {summary:?}");
    }
    assert_eq!(summary.len(), 5);
}

#[test]
fn レート制限と読取前に拒否した接続と停止時の接続を記録する() {
    let relay = start(|config| {
        config.limits.max_connections_per_ip = 1;
        config.limits.event_rate_per_sec = 1;
        config.limits.event_burst = 1;
        config.limits.created_at_past_secs = 0;
    });
    let mut client = relay.connect();
    client.publish_accepted(&note(1, 1, SECRET));
    let second = note(1, 2, SECRET);
    client.send_text(event_message(&second));
    assert_eq!(client.recv()[2], false);
    assert_eq!(relay.try_connect_with(&[]).err(), Some(429));

    let lines = stop_and_read(relay);
    let refused = of_kind(&lines, "event")
        .into_iter()
        .find(|line| line["id"] == hex_id(&second))
        .unwrap();
    assert_eq!(refused["reason"], "rate_limited");
    let http = of_kind(&lines, "http");
    assert_eq!(http.len(), 1);
    assert_eq!(
        fields(http[0], ["src", "status", "method", "path"]),
        [&json!("127.0.0.1"), &json!(429), &MISSING, &MISSING]
    );
    let end = of_kind(&lines, "close");
    assert_eq!(end.len(), 1);
    assert_eq!(end[0]["events"], 2);
}

#[test]
fn 認証の成功と失敗を_公開鍵と理由だけで記録する() {
    let relay = start(|config| {
        config.nips.nip42 = true;
        let url = "wss://relay.example/".to_owned();
        config.server.public_url = Some(PublicUrl::try_from(url).unwrap());
    });
    let mut client = relay.connect();
    let challenge = client.recv()[1].as_str().unwrap().to_owned();
    let answer = |seed: u64, challenge: &str| {
        let tags = [["relay", "wss://relay.example"], ["challenge", challenge]]
            .map(|tag| tag.map(str::to_owned).to_vec());
        SigningKey::from_seed(seed).sign_event(now(), 22242, tags.into(), SECRET)
    };
    let as_auth = |event: &Event| event_message(event).replacen("EVENT", "AUTH", 1);
    let (right, wrong) = (answer(1, &challenge), answer(2, SECRET));
    client.send_text(as_auth(&right));
    assert_eq!(client.recv()[2], true);
    send_and_expect_refusal(&mut client, as_auth(&wrong));
    let unreadable = "ab".repeat(32);
    send_and_expect_refusal(
        &mut client,
        format!("[\"AUTH\",{{\"id\":\"{unreadable}\"}}]"),
    );
    close(client);

    let lines = stop_and_read(relay);
    let summary: Vec<_> = of_kind(&lines, "auth")
        .into_iter()
        .map(|line| json!(fields(line, ["src", "pubkey", "result", "reason"])))
        .collect();
    assert_eq!(
        summary,
        [
            json!(["127.0.0.1", author(&right), "accepted", null]),
            json!(["127.0.0.1", author(&wrong), "refused", "wrong_challenge"]),
            json!(["127.0.0.1", null, "refused", "malformed"]),
        ]
    );
    let end = of_kind(&lines, "close");
    assert_eq!(
        fields(end[0], ["events", "queries"]),
        [&json!(0), &json!(0)]
    );
}

#[test]
fn 再起動しても既存ログに追記する() {
    let mut relay = start(|_| {});
    relay.connect();
    relay.restart();
    relay.connect();
    let lines = stop_and_read(relay);
    assert_eq!(of_kind(&lines, "open").len(), 2);
    assert_eq!(of_kind(&lines, "close").len(), 2);
}

#[test]
fn 無効ならディレクトリを作らず_有効時に作成できなければ起動しない() {
    let mut relay = start(|config| config.access_log.enabled = false);
    relay.connect();
    relay.stop();
    assert!(!relay.folder().join("log").exists());

    let dir = temporary_dir();
    let mut config = small_config(dir.path());
    config.access_log.enabled = true;
    config.access_log.dir = dir.path().join("occupied");
    std::fs::write(&config.access_log.dir, "").unwrap();
    let error = Relay::start(config).unwrap_err();
    assert!(matches!(error, StartError::AccessLog(_)), "{error}");
}
