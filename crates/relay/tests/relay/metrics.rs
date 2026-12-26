use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use sabotenic_proto::signing::SigningKey;
use sabotenic_relay::config::Config;
use serde_json::json;
use tungstenite::Message;

use crate::common::{
    PATIENCE, TestRelay, author, event_message, exchange, hex_id, note, now, wait_until,
};
use crate::prometheus::{Kind, Page};

const GET_METRICS: &str = "GET /metrics HTTP/1.1\r\nHost: localhost\r\n\r\n";

pub fn serve_metrics(config: &mut Config) {
    config.metrics.listen = Some(SocketAddr::from(([127, 0, 0, 1], 0)).into());
}

fn start(adjust: impl FnOnce(&mut Config)) -> TestRelay {
    TestRelay::start(|config| {
        serve_metrics(config);
        adjust(config);
    })
}

fn dial(relay: &TestRelay) -> TcpStream {
    let stream = TcpStream::connect(relay.metrics_address()).unwrap();
    stream.set_read_timeout(Some(PATIENCE)).unwrap();
    stream
}

pub fn read_metrics(relay: &TestRelay) -> Page {
    let response = exchange(dial(relay), GET_METRICS);
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with("HTTP/1.1 200 "), "{head}");
    Page::parse(body)
}

pub fn page_where(relay: &TestRelay, what: &str, is_true: impl Fn(&Page) -> bool) -> Page {
    let mut page = read_metrics(relay);
    wait_until(what, || {
        page = read_metrics(relay);
        is_true(&page)
    });
    page
}

#[test]
fn 投稿の結果を_理由ごとに_1_件ずつ数える() {
    let relay = start(|config| {
        config.limits.max_content_length = 1_000;
    });
    let mut client = relay.connect();
    let first = note(1, now(), "a");
    client.publish_accepted(&first);
    assert!(client.publish(&first).0);
    let key = SigningKey::from_seed(2);
    let profile = |created_at| key.sign_event(created_at, 0, vec![], "{}");
    let (old, new) = (profile(now() - 10), profile(now()));
    client.publish_accepted(&old);
    client.publish_accepted(&new);
    assert!(!client.publish(&profile(now() - 20)).0);
    client.publish_accepted(&key.sign_event(now(), 20_001, vec![], "ephemeral"));
    assert!(!client.publish(&note(1, now(), "x".repeat(1_001))).0);
    let mut forged = note(1, now(), "b");
    forged.sig[63] ^= 1;
    assert!(!client.publish(&forged).0);
    client.send_text("[\"EVENT\",{}]");
    client.recv();

    let page = read_metrics(&relay);
    let events = |result| page.labeled("sabotenic_events_total", result);
    assert_eq!(events("stored"), 2.0);
    assert_eq!(events("replaced"), 1.0);
    assert_eq!(events("duplicate"), 1.0);
    assert_eq!(events("broadcast"), 1.0);
    assert_eq!(events("refused"), 4.0);
    assert_eq!(events("failed"), 0.0);
    let refused = |reason| page.labeled("sabotenic_events_refused_total", reason);
    assert_eq!(refused("superseded"), 1.0);
    assert_eq!(refused("content_too_long"), 1.0);
    assert_eq!(refused("invalid_signature"), 1.0);
    assert_eq!(refused("malformed"), 1.0);
    assert_eq!(page.sum("sabotenic_events_refused_total"), 4.0);
    assert_eq!(
        page.labeled("sabotenic_messages_received_total", "EVENT"),
        9.0
    );
    assert_eq!(page.sum("sabotenic_messages_received_total"), 9.0);

    let written = page.value("sabotenic_commit_events_total");
    assert_eq!(written, 4.0);
    assert_eq!(page.value("sabotenic_event_ok_seconds_count"), written);
    assert!(page.value("sabotenic_event_ok_seconds_sum") > 0.0);
    let commits = page.value("sabotenic_commit_seconds_count");
    assert!((1.0..=written).contains(&commits), "{commits}");
    assert_eq!(page.value("sabotenic_write_queue_events"), 0.0);
    assert_eq!(page.value("sabotenic_database_events"), 2.0);
}

#[test]
fn 購読と配信と_closed_の理由を数え_終わった購読は今の数から引く() {
    let relay = start(|config| {
        config.limits.max_subscriptions = 2;
        config.nips.nip45 = true;
    });
    let mut reader = relay.connect();
    let mut writer = relay.connect();
    reader.send(json!(["REQ", "d", {"search": "x"}]));
    assert_eq!(reader.recv()[0], "CLOSED");
    for id in ["a", "b"] {
        assert!(reader.query(id, json!({"kinds": [1]})).is_empty());
    }
    reader.send(json!(["REQ", "c", {"kinds": [1]}]));
    assert_eq!(reader.recv()[0], "CLOSED");
    reader.send(json!(["REQ", "e", {"kinds": "x"}]));
    assert_eq!(reader.recv()[0], "CLOSED");
    let event = note(1, now(), "a");
    writer.publish_accepted(&event);
    for _ in 0..2 {
        assert_eq!(reader.recv()[2]["id"], hex_id(&event));
    }
    writer.send(json!(["COUNT", "n", {"kinds": [1]}]));
    assert_eq!(writer.recv()[2]["count"], 1);

    let page = read_metrics(&relay);
    assert_eq!(page.value("sabotenic_subscriptions_open"), 2.0);
    assert_eq!(page.value("sabotenic_subscriptions_opened_total"), 2.0);
    assert_eq!(page.value("sabotenic_event_deliveries_total"), 2.0);
    assert_eq!(page.value("sabotenic_req_eose_seconds_count"), 2.0);
    assert!(page.value("sabotenic_query_busy_seconds_total") > 0.0);
    assert!(page.value("sabotenic_subscription_index_bytes") > 0.0);
    let closed = |reason| page.labeled("sabotenic_requests_closed_total", reason);
    assert_eq!(closed("too_many_subscriptions"), 1.0);
    assert_eq!(closed("unsupported"), 1.0);
    assert_eq!(closed("malformed"), 1.0);
    assert_eq!(page.sum("sabotenic_requests_closed_total"), 3.0);
    let messages = |of| page.labeled("sabotenic_messages_received_total", of);
    assert_eq!((messages("REQ"), messages("COUNT")), (5.0, 1.0));

    reader.send(json!(["CLOSE", "a"]));
    let page = page_where(&relay, "CLOSE で 1 つ減る", |page| {
        page.value("sabotenic_subscriptions_open") == 1.0
    });
    assert_eq!(
        page.labeled("sabotenic_messages_received_total", "CLOSE"),
        1.0
    );
    drop(reader);
    page_where(&relay, "切断で全部減る", |page| {
        page.value("sabotenic_subscriptions_open") == 0.0
    });
}

#[test]
fn 書き込みを待つイベントの数とメモリを出し_書き終われば_0_に戻る() {
    let relay = start(|config| {
        config.storage.commit_interval_ms = 1_000;
    });
    let mut client = relay.connect();
    client.publish_accepted(&note(1, now(), "a"));
    client.send_text(event_message(&note(1, now(), "b")));
    let page = page_where(&relay, "2 件目が書き込みを待つ", |page| {
        page.value("sabotenic_write_queue_events") == 1.0
    });
    assert!(page.labeled("sabotenic_memory_bytes", "write_queue") > 0.0);
    assert_eq!(client.recv()[2], true);
    let page = read_metrics(&relay);
    assert_eq!(page.value("sabotenic_write_queue_events"), 0.0);
    assert_eq!(page.value("sabotenic_commit_seconds_count"), 2.0);
    let waited = page.value("sabotenic_event_ok_seconds_sum");
    assert!((0.3..PATIENCE.as_secs_f64()).contains(&waited), "{waited}");
}

#[test]
fn 書き込みの枠の空きを待ったイベントを_満杯だった枠ごとに数える() {
    let relay = start(|config| {
        config.storage.write_queue_bytes = config.limits.max_message_bytes;
        config.storage.commit_interval_ms = 200;
    });
    let mut client = relay.connect();
    client.publish_accepted(&note(1, now(), "a"));
    let waits = |page: &Page, share| page.labeled("sabotenic_write_queue_waits_total", share);
    let page = read_metrics(&relay);
    assert_eq!(page.sum("sabotenic_write_queue_waits_total"), 0.0);
    let share_of_source = Config::default().limits.max_message_bytes / 8;
    let more_than_half_with_its_json = "x".repeat(share_of_source / 4);
    for seed in 1..=3 {
        client.send_text(event_message(&note(
            seed,
            now(),
            more_than_half_with_its_json.clone(),
        )));
    }
    for _ in 0..3 {
        assert_eq!(client.recv()[2], true);
    }
    let page = read_metrics(&relay);
    assert_eq!(waits(&page, "source"), 2.0);
    assert_eq!((waits(&page, "network"), waits(&page, "relay")), (0.0, 0.0));
    assert_eq!(page.labeled("sabotenic_events_total", "stored"), 4.0);
}

#[test]
fn 値の多い購読も_登録が終われば_1_件として数え_置き換えても今の数は増えない() {
    let relay = start(|_| {});
    let mut client = relay.connect();
    let topics: Vec<String> = (0..2_000).map(|n| n.to_string()).collect();
    for _ in 0..2 {
        assert!(client.query("s", json!({ "#t": topics })).is_empty());
    }
    let page = read_metrics(&relay);
    assert_eq!(page.value("sabotenic_subscriptions_open"), 1.0);
    assert_eq!(page.value("sabotenic_subscriptions_opened_total"), 2.0);
    assert_eq!(page.value("sabotenic_subscriptions_registering"), 0.0);
    assert_eq!(page.value("sabotenic_req_eose_seconds_count"), 2.0);
}

#[test]
fn 頻度の上限を超えた要求は_形式が正しくなくても_頻度の超過として数える() {
    let relay = start(|config| {
        config.limits.req_rate_per_sec = 1;
        config.limits.req_burst = 1;
    });
    let mut client = relay.connect();
    for request in [
        json!(["REQ", "a", {"kinds": [1]}]),
        json!(["REQ", "b", {"kinds": [1]}]),
        json!(["REQ", "c", {"kinds": "x"}]),
    ] {
        client.send(request);
        client.recv();
    }
    let page = read_metrics(&relay);
    let closed = |reason| page.labeled("sabotenic_requests_closed_total", reason);
    assert_eq!((closed("rate_limited"), closed("malformed")), (2.0, 0.0));
}

#[test]
fn 接続の数と_拒否と切断の理由を数える() {
    let relay = start(|config| {
        config.limits.max_connections = 2;
        config.limits.handshake_timeout_secs = 1;
    });
    let mut polite = relay.connect();
    let mut binary = relay.connect();
    let Err(status) = relay.try_connect_with(&[]) else {
        panic!("上限を超えた接続は拒否するはず");
    };
    assert_eq!(status, 503);
    let page = page_where(&relay, "2 本とも開く", |page| {
        page.value("sabotenic_connections_open") == 2.0
    });
    assert_eq!(page.value("sabotenic_connections_accepted_total"), 3.0);
    assert_eq!(page.value("sabotenic_connections_opened_total"), 2.0);
    let refused = |page: &Page, reason| page.labeled("sabotenic_connections_refused_total", reason);
    assert_eq!(refused(&page, "relay_full"), 1.0);
    assert_eq!(page.sum("sabotenic_connections_refused_total"), 1.0);
    let responses = |page: &Page, status| page.labeled("sabotenic_http_responses_total", status);
    assert_eq!(
        (responses(&page, "101"), responses(&page, "503")),
        (2.0, 1.0)
    );

    binary.socket.send(Message::binary(vec![1, 2, 3])).unwrap();
    binary.recv();
    polite.send_text("[\"HELLO\"]");
    polite.recv();
    polite.socket.close(None).unwrap();
    polite.wait_for_close();
    drop(binary);
    let page = page_where(&relay, "2 本とも閉じる", |page| {
        page.value("sabotenic_connections_open") == 0.0
    });
    assert_eq!(
        page.labeled("sabotenic_connections_closed_total", "closed"),
        1.0
    );
    assert_eq!(page.sum("sabotenic_connections_closed_total"), 2.0);
    assert_eq!(
        page.labeled("sabotenic_messages_received_total", "binary"),
        1.0
    );
    assert_eq!(
        page.labeled("sabotenic_messages_received_total", "unknown"),
        1.0
    );
    assert!(page.value("sabotenic_sent_bytes_total") > 0.0);

    let silent = relay.dial();
    let page = page_where(&relay, "ハンドシェイクの時間切れ", |page| {
        refused(page, "handshake_timed_out") == 1.0
    });
    assert_eq!(page.sum("sabotenic_connections_refused_total"), 2.0);
    drop(silent);
}

#[cfg(target_os = "linux")]
#[test]
fn 応答を受け取りきらない接続は_拒否に数えない() {
    use socket2::{Domain, Socket, Type};

    let dir = crate::common::temporary_dir();
    let icon = dir.path().join("icon.png");
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.resize(256 * 1024, 0);
    std::fs::write(&icon, &png).unwrap();
    let relay = start(|config| {
        config.limits.handshake_timeout_secs = 1;
        config.web.icon = icon;
    });
    let socket = Socket::new(Domain::IPV4, Type::STREAM, None).unwrap();
    socket.set_tcp_mss(536).unwrap();
    socket.set_recv_buffer_size(4096).unwrap();
    socket.connect(&relay.address().into()).unwrap();
    let mut slow = TcpStream::from(socket);
    slow.write_all(b"GET /icon.png HTTP/1.1\r\nHost: relay.example\r\n\r\n")
        .unwrap();
    std::thread::sleep(Duration::from_millis(1_500));
    let mut answer = Vec::new();
    let _ = slow.read_to_end(&mut answer);
    assert!(answer.starts_with(b"HTTP/1.1 200 "));
    assert!(answer.len() < png.len(), "{}", answer.len());

    let page = read_metrics(&relay);
    assert_eq!(page.labeled("sabotenic_http_responses_total", "200"), 1.0);
    assert_eq!(page.sum("sabotenic_connections_refused_total"), 0.0);
}

#[test]
fn 公開用の待ち受けは_metrics_に_404_を返し_計測用の待ち受けは_metrics_以外に答えない() {
    let relay = start(|_| {});
    let public = relay.http("GET /metrics HTTP/1.1\r\nHost: relay.example\r\n\r\n");
    assert!(public.starts_with("HTTP/1.1 404 "), "{public}");

    let ask = |request: &str| exchange(dial(&relay), request);
    let answer = ask(GET_METRICS);
    let (head, body) = answer.split_once("\r\n\r\n").unwrap();
    assert!(
        head.contains("Content-Type: text/plain; version=0.0.4"),
        "{head}"
    );
    assert!(
        head.contains(&format!("Content-Length: {}", body.len())),
        "{head}"
    );
    assert!(body.len() < 24 * 1024, "{}", body.len());
    let head_only = ask("HEAD /metrics HTTP/1.1\r\nHost: x\r\n\r\n");
    assert!(head_only.starts_with("HTTP/1.1 200 "), "{head_only}");
    assert!(head_only.ends_with("\r\n\r\n"), "{head_only}");
    for (request, status) in [
        ("GET / HTTP/1.1\r\nHost: x\r\n\r\n", 404),
        ("GET /metrics/x HTTP/1.1\r\nHost: x\r\n\r\n", 404),
        (
            "POST /metrics HTTP/1.1\r\nHost: x\r\nContent-Length: 0\r\n\r\n",
            405,
        ),
        ("nonsense\r\n\r\n", 400),
    ] {
        let answer = ask(request);
        let expected = format!("HTTP/1.1 {status} ");
        assert!(answer.starts_with(&expected), "{request:?}: {answer}");
        assert!(answer.ends_with("\r\n\r\n"), "{request:?}: {answer}");
    }
}

#[test]
fn 計測用の待ち受けは_大きすぎるヘッダーを拒否し_要求を送り終えない接続が並んでも数秒で応答する() {
    let relay = start(|_| {});
    let long = format!("GET /metrics HTTP/1.1\r\nX: {}\r\n\r\n", "x".repeat(8_000));
    let mut stream = dial(&relay);
    let _ = stream.write_all(long.as_bytes());
    let mut answer = Vec::new();
    let _ = stream.read_to_end(&mut answer);
    assert!(answer.starts_with(b"HTTP/1.1 431 "));

    let unfinished = ["", "GET /metrics HTTP/1.1\r\n"];
    let began = Instant::now();
    let waiting: Vec<_> = (0..12)
        .map(|n| {
            let mut stream = dial(&relay);
            stream.write_all(unfinished[n % 2].as_bytes()).unwrap();
            stream
        })
        .collect();
    read_metrics(&relay);
    let elapsed = began.elapsed();
    let expected = Duration::from_secs(2)..Duration::from_secs(8);
    assert!(expected.contains(&elapsed), "{elapsed:?}");
    drop(waiting);
    relay.connect().publish_accepted(&note(1, now(), "a"));
}

#[test]
fn 指標の名前と型が変わらず_ラベルに外部から届いた値が出ない() {
    let relay = start(|_| {});
    let event = note(1, now(), "secret-content");
    let mut client = relay
        .try_connect_with(&[("user-agent", "secret-agent"), ("origin", "https://secret")])
        .unwrap_or_else(|status| panic!("接続できない（{status}）"));
    client.publish_accepted(&event);
    client.query("secret-id", json!({"authors": [author(&event)]}));
    client.send_text("[\"SECRET\",1]");
    client.recv();

    let page = read_metrics(&relay);
    for value in page.label_values() {
        let is_status_or_bound = value.parse::<f64>().is_ok();
        let is_short_word = value.len() <= 25
            && value
                .bytes()
                .all(|b| b.is_ascii_alphabetic() || b"_-".contains(&b));
        assert!(is_status_or_bound || is_short_word, "{value}");
        assert!(!value.to_ascii_lowercase().contains("secret"), "{value}");
    }
    let expected = [
        ("sabotenic_access_log_omitted_lines_total", Kind::Counter),
        ("sabotenic_authentications_failed_total", Kind::Counter),
        ("sabotenic_authentications_total", Kind::Counter),
        ("sabotenic_commit_events_total", Kind::Counter),
        ("sabotenic_commit_seconds", Kind::Histogram),
        ("sabotenic_connections_accepted_total", Kind::Counter),
        ("sabotenic_connections_closed_total", Kind::Counter),
        ("sabotenic_connections_open", Kind::Gauge),
        ("sabotenic_connections_opened_total", Kind::Counter),
        ("sabotenic_connections_refused_total", Kind::Counter),
        ("sabotenic_database_events", Kind::Gauge),
        ("sabotenic_database_map_bytes", Kind::Gauge),
        ("sabotenic_database_save_limit_bytes", Kind::Gauge),
        ("sabotenic_database_used_bytes", Kind::Gauge),
        ("sabotenic_event_deliveries_total", Kind::Counter),
        ("sabotenic_event_ok_seconds", Kind::Histogram),
        ("sabotenic_events_refused_total", Kind::Counter),
        ("sabotenic_events_total", Kind::Counter),
        ("sabotenic_http_responses_total", Kind::Counter),
        ("sabotenic_management_calls_total", Kind::Counter),
        ("sabotenic_memory_bytes", Kind::Gauge),
        ("sabotenic_memory_limit_bytes", Kind::Gauge),
        ("sabotenic_messages_received_total", Kind::Counter),
        ("sabotenic_profile_notices_total", Kind::Counter),
        ("sabotenic_query_busy_seconds_total", Kind::Counter),
        ("sabotenic_query_queue_jobs", Kind::Gauge),
        ("sabotenic_req_eose_seconds", Kind::Histogram),
        ("sabotenic_requests_closed_total", Kind::Counter),
        ("sabotenic_sent_bytes_total", Kind::Counter),
        ("sabotenic_subscription_index_bytes", Kind::Gauge),
        ("sabotenic_subscriptions_open", Kind::Gauge),
        ("sabotenic_subscriptions_opened_total", Kind::Counter),
        ("sabotenic_subscriptions_registering", Kind::Gauge),
        ("sabotenic_syncs_finished_total", Kind::Counter),
        ("sabotenic_syncs_open", Kind::Gauge),
        ("sabotenic_syncs_opened_total", Kind::Counter),
        ("sabotenic_syncs_refused_total", Kind::Counter),
        ("sabotenic_write_queue_events", Kind::Gauge),
        ("sabotenic_write_queue_waits_total", Kind::Counter),
    ];
    assert_eq!(page.kinds(), expected.into_iter().collect());
    let limit = |of| page.labeled("sabotenic_memory_limit_bytes", of);
    let config = Config::default();
    assert_eq!(limit("send"), config.max_send_memory() as f64);
    let subscriptions = config.max_subscription_memory() as f64;
    assert_eq!(limit("subscriptions_and_queries"), subscriptions);
    let write_queue = config.storage.write_queue_bytes as f64;
    assert_eq!(limit("write_queue"), write_queue);
    assert_eq!(limit("syncs"), config.max_sync_memory() as f64);
}

#[test]
fn 既定では待ち受けを開かない() {
    let relay = TestRelay::start(|_| {});
    assert!(relay.metrics_listen_address().is_none());
}

#[cfg(unix)]
#[test]
fn unix_ドメインソケットでも計測値を返し_停止するとファイルを削除する() {
    use std::os::unix::net::UnixStream;

    use sabotenic_relay::config::ListenAddress;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("metrics.sock");
    let mut relay = TestRelay::start(|config| {
        config.metrics.listen = Some(ListenAddress::Unix(path.clone()));
    });
    let mut client = relay.connect();
    client.publish_accepted(&note(1, now(), "a"));
    let response = exchange(UnixStream::connect(&path).unwrap(), GET_METRICS);
    let (_, body) = response.split_once("\r\n\r\n").unwrap();
    assert_eq!(Page::parse(body).value("sabotenic_connections_open"), 1.0);
    drop(client);
    relay.stop();
    assert!(!path.exists());
}
