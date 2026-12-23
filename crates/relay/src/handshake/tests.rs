use std::net::IpAddr;

use super::response::{CLOSE, CORS, NOSTR_JSON, write_refusal};
use super::*;
use crate::search_page::SearchPage;
use crate::test_support::{TemporaryDir, country, temporary_dir};

const UPGRADE: &str = "Upgrade: websocket\r\nConnection: Upgrade\r\n\
    Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n";

fn rules(config: &Config) -> HandshakeRules {
    config.validate().unwrap();
    HandshakeRules::new(
        config,
        Arc::new(Moderation::open(config, None).unwrap()),
        CountryRules::load(&config.access).unwrap(),
        Icon::load(&config.web).unwrap(),
    )
}

fn exchange(config: &Config, request: &str) -> (Option<Answer<'static>>, String) {
    let rules = rules(config);
    let mut out = Vec::new();
    let peer = IpAddr::from([127, 0, 0, 1]).into();
    let answer = rules
        .answer(request.as_bytes(), peer, |_| true, &mut out)
        .map(|reply| match reply.answer {
            Answer::Upgraded { head_len } => Answer::Upgraded { head_len },
            Answer::Called(call) => Answer::Called(call),
            Answer::Finished | Answer::FinishedWithSharedBody(_) => Answer::Finished,
        });
    (answer, String::from_utf8(out).unwrap())
}

fn status(request: &str) -> String {
    let (answer, response) = exchange(&Config::default(), request);
    assert!(answer.is_some(), "{request}");
    let status = response.split(' ').nth(1).unwrap_or_default().to_owned();
    if status != "101" {
        assert_readable_from_browsers(&response);
    }
    status
}

fn assert_readable_from_browsers(response: &str) {
    let (head, _) = response.split_once("\r\n\r\n").unwrap();
    for (name, value) in CORS {
        let line = format!("{name}: {value}");
        let count = head.split("\r\n").filter(|found| *found == line).count();
        assert_eq!(count, 1, "{line}: {head}");
    }
}

#[test]
fn ルートパスのみアップグレードを受理する() {
    let request =
        |target: &str| format!("GET {target} HTTP/1.1\r\nHost: relay.example\r\n{UPGRADE}\r\n");
    let (answer, response) = exchange(&Config::default(), &request("/"));
    assert_eq!(
        answer,
        Some(Answer::Upgraded {
            head_len: request("/").len()
        })
    );
    assert!(response.contains("s3pPLMBiTxaQ9kYGzzhZRbK+xOo="));
    assert_eq!(status(&request("/?token=1")), "101");
    for target in ["/chat", "//", "/index.html?x=/", "*"] {
        assert_eq!(status(&request(target)), "404", "{target}");
    }
}

#[test]
fn 応答と一緒に接続元_国_リクエスト概要を返す() {
    let config = only_japan();
    let rules = rules(&config);
    let proxy = Source::from(IpAddr::from([127, 0, 0, 1]));
    let client = Source::from(IpAddr::from([192, 0, 2, 1]));
    let from_japan = "X-Real-IP: 192.0.2.1\r\nX-Country: JP\r\n";
    let from_abroad = "X-Real-IP: 192.0.2.1\r\nX-Country: US\r\n";
    for (line, more, status, source, code) in [
        ("GET /?q=a", UPGRADE, 101, client, Some("JP")),
        ("GET /other?q=a", "", 404, client, Some("JP")),
        ("OPTIONS /", "", 204, client, Some("JP")),
        ("GET /", "", 403, client, Some("US")),
        ("GET /", "", 400, proxy, None),
    ] {
        let about_client = match status {
            400 => "",
            403 => from_abroad,
            _ => from_japan,
        };
        let request = format!(
            "{line} HTTP/1.1\r\nHost: relay.example\r\nOrigin: https://client.example\r\n\
             User-Agent: test\r\nUser-Agent: second\r\n{about_client}{more}\r\n"
        );
        let mut out = Vec::new();
        let reply = rules.answer(request.as_bytes(), proxy, |_| true, &mut out);
        assert_eq!(status_of(&out), Some(status), "{line}");
        let (method, target) = line.split_once(' ').unwrap();
        let expected = Visit {
            source,
            country: code.map(country),
            request: Some(RequestSummary {
                method,
                path: target.split('?').next().unwrap(),
                user_agent: Some(b"test"),
                origin: Some(b"https://client.example"),
            }),
        };
        assert_eq!(reply.unwrap().visit, expected, "{line}");
    }

    let mut out = Vec::new();
    let unreadable = rules.answer(b"nonsense\r\n\r\n", proxy, |_| true, &mut out);
    assert_eq!(unreadable.unwrap().visit, Visit::without_request(proxy));
    assert_eq!(status_of(&out), Some(400));
    assert_eq!(status_of(b""), None);
    assert_eq!(status_of(REFUSAL_WHEN_FULL), Some(503));
    assert_eq!(status_of(REFUSAL_FOR_SOURCE), Some(429));
}

#[test]
fn 未完了のリクエストには応答しない() {
    let whole = format!("GET / HTTP/1.1\r\nHost: relay.example\r\n{UPGRADE}\r\n");
    let (answer, response) = exchange(&Config::default(), &whole[..whole.len() - 1]);
    assert_eq!(answer, None);
    assert_eq!(response, "");
}

#[test]
fn 本文を持つアップグレード要求を拒否する() {
    for header in ["Content-Length: 5", "Transfer-Encoding: chunked"] {
        let request = format!("GET / HTTP/1.1\r\nHost: relay.example\r\n{UPGRADE}{header}\r\n\r\n");
        assert_eq!(status(&request), "400", "{header}");
    }
    let request =
        format!("GET / HTTP/1.1\r\nHost: relay.example\r\n{UPGRADE}Content-Length: 0\r\n\r\n");
    assert_eq!(status(&request), "101");
}

#[test]
fn nip_11_応答に_cors_ヘッダーを付ける() {
    let request = "GET / HTTP/1.1\r\nHost: relay.example\r\n\
        Accept: application/nostr+json\r\n\r\n";
    let (answer, response) = exchange(&Config::default(), request);
    assert_eq!(answer, Some(Answer::Finished));
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with("HTTP/1.1 200 "));
    assert_readable_from_browsers(&response);
    assert!(head.contains("\r\nContent-Type: application/nostr+json\r\n"));
    assert!(head.contains("\r\nConnection: close"));
    assert!(serde_json::from_str::<serde_json::Value>(body).is_ok());

    let (_, head_only) = exchange(&Config::default(), &request.replace("GET", "HEAD"));
    assert_eq!(head_only.strip_suffix("\r\n\r\n"), Some(head));
}

#[test]
fn アップグレードでも_nip_11_でもないリクエストに応答する() {
    let status_of = |method: &str| {
        status(&format!(
            "{method} / HTTP/1.1\r\nHost: relay.example\r\n\r\n"
        ))
    };
    assert_eq!(status_of("GET"), "426");
    assert_eq!(status_of("HEAD"), "426");
    assert_eq!(status_of("OPTIONS"), "204");
    assert_eq!(status_of("POST"), "405");
    assert_eq!(status("nonsense\r\n\r\n"), "400");
}

#[test]
fn アップグレードエラーや不正リクエストの拒否応答にも_cors_ヘッダーを付ける() {
    let upgrade = |method: &str, version: &str, more: &str| {
        status(&format!(
            "{method} / HTTP/1.1\r\nHost: relay.example\r\nUpgrade: websocket\r\n\
             Connection: Upgrade\r\nSec-WebSocket-Version: {version}\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n{more}\r\n"
        ))
    };
    assert_eq!(upgrade("GET", "13", ""), "101");
    assert_eq!(upgrade("GET", "12", ""), "426");
    assert_eq!(upgrade("POST", "13", ""), "405");
    assert_eq!(upgrade("GET", "13", "Content-Length: 5\r\n"), "400");
    let padding = "x".repeat(Config::default().limits.max_http_head_bytes);
    assert_eq!(upgrade("GET", "13", &format!("X: {padding}\r\n")), "431");
    assert_eq!(status("GET / HTTP/3.0\r\n\r\n"), "505");
}

const FROM_A_BROWSER: &str =
    "Accept: text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8\r\n";

fn with_search_page() -> Config {
    let mut config = Config::default();
    config.web.search_page = true;
    config
}

fn content_type(response: &str) -> &str {
    let (head, _) = response.split_once("\r\n\r\n").unwrap();
    head.split("\r\n")
        .find_map(|line| line.strip_prefix("Content-Type: "))
        .unwrap_or_default()
}

#[test]
fn 検索のページは_有効にしたときに_html_を受け入れる要求にだけ返す() {
    const PAGE: (&str, &str) = ("200", "text/html; charset=utf-8");
    const DOCUMENT: (&str, &str) = ("200", NOSTR_JSON);
    const REFUSAL: (&str, &str) = ("426", "text/plain; charset=utf-8");
    for (headers, expected) in [
        (FROM_A_BROWSER, PAGE),
        ("Accept: text/html\r\n", PAGE),
        ("Accept: */*\r\nAccept: TEXT/HTML;q=0.5\r\n", PAGE),
        ("Accept: application/nostr+json\r\n", DOCUMENT),
        ("Accept: text/html, application/nostr+json\r\n", DOCUMENT),
        (
            "Accept: application/nostr+json;q=0.1\r\nAccept: text/html\r\n",
            DOCUMENT,
        ),
        ("", REFUSAL),
        ("Accept: */*\r\n", REFUSAL),
        ("Accept: text/*\r\n", REFUSAL),
        ("Accept: application/json, text/html-like\r\n", REFUSAL),
    ] {
        for method in ["GET", "HEAD"] {
            let request = format!("{method} / HTTP/1.1\r\nHost: relay.example\r\n{headers}\r\n");
            for (config, expected) in [
                (with_search_page(), expected),
                (
                    Config::default(),
                    if expected == PAGE { REFUSAL } else { expected },
                ),
            ] {
                let (answer, response) = exchange(&config, &request);
                assert_eq!(answer, Some(Answer::Finished));
                let status = response.split(' ').nth(1).unwrap();
                assert_eq!((status, content_type(&response)), expected, "{request}");
                assert!(response.contains("\r\nVary: Accept, Upgrade\r\n"));
                assert_readable_from_browsers(&response);
            }
        }
    }
}

#[test]
fn 検索ページを有効化しても他のリクエストへの応答は変わらない() {
    let config = with_search_page();
    for (line, more, expected) in [
        ("GET /", UPGRADE, "101"),
        ("GET /?q=nostr", UPGRADE, "101"),
        ("GET /?q=nostr", "", "200"),
        ("GET /search", "", "404"),
        ("GET /favicon.ico", "", "404"),
        ("HEAD /index.html", "", "404"),
        ("OPTIONS /", "", "204"),
        ("POST /", "", "405"),
        ("GET /", "Sec-WebSocket-Key: x\r\n", "426"),
    ] {
        let request =
            format!("{line} HTTP/1.1\r\nHost: relay.example\r\n{FROM_A_BROWSER}{more}\r\n");
        let (_, response) = exchange(&config, &request);
        assert_eq!(response.split(' ').nth(1), Some(expected), "{line} {more}");
    }
}

#[test]
fn head_には検索ページのヘッダーだけを返す() {
    let request = format!("GET / HTTP/1.1\r\nHost: relay.example\r\n{FROM_A_BROWSER}\r\n");
    let (_, response) = exchange(&with_search_page(), &request);
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    assert_eq!(body.as_bytes(), SearchPage::new(None).body());
    assert!(head.contains(&format!("\r\nContent-Length: {}", body.len())));
    assert!(head.contains("\r\nConnection: close"));
    let (_, head_only) = exchange(&with_search_page(), &request.replace("GET", "HEAD"));
    assert_eq!(head_only.strip_suffix("\r\n\r\n"), Some(head));
}

const ICON: &[u8] = b"\x89PNG\r\n\x1a\nicon";

fn with_icon(mut config: Config) -> (Config, TemporaryDir) {
    let dir = temporary_dir();
    config.web.icon = dir.path().join("relay.png");
    std::fs::write(&config.web.icon, ICON).unwrap();
    (config, dir)
}

#[test]
fn アイコンは_設定したときに_決まったパスでだけ返す() {
    let (config, _dir) = with_icon(with_search_page());
    for (line, more, expected) in [
        ("GET /icon.png", "", "200"),
        ("GET /icon.png?v=2", FROM_A_BROWSER, "200"),
        ("GET /icon.png", "Accept: application/nostr+json\r\n", "200"),
        ("GET /icon.png", UPGRADE, "200"),
        ("HEAD /icon.png", "", "200"),
        ("OPTIONS /icon.png", "", "204"),
        ("POST /icon.png", "", "405"),
        ("GET /icon.png/", "", "404"),
        ("GET /ICON.PNG", "", "404"),
        ("GET /relay.png", "", "404"),
        ("GET /favicon.ico", "", "404"),
        ("GET /", UPGRADE, "101"),
        ("GET /", "", "426"),
        ("OPTIONS /", "", "204"),
    ] {
        let request = format!("{line} HTTP/1.1\r\nHost: relay.example\r\n{more}\r\n");
        let (_, response) = exchange(&config, &request);
        assert_eq!(response.split(' ').nth(1), Some(expected), "{line} {more}");
        if expected != "101" {
            assert_readable_from_browsers(&response);
        }
        if line.contains(ICON_PATH) {
            assert_eq!(status(&request), "404", "{line} {more}");
        }
    }
}

#[test]
fn アイコン本文はコピーせずに起動時に読み込んだスライスを渡す() {
    let (config, _dir) = with_icon(Config::default());
    let rules = rules(&config);
    let ask = |method: &str| {
        let request = format!("{method} /icon.png HTTP/1.1\r\nHost: relay.example\r\n\r\n");
        let mut out = Vec::new();
        let peer = IpAddr::from([127, 0, 0, 1]).into();
        let answer = rules.answer(request.as_bytes(), peer, |_| true, &mut out);
        (answer.unwrap().answer, String::from_utf8(out).unwrap())
    };
    let (answer, head) = ask("GET");
    let Answer::FinishedWithSharedBody(body) = answer else {
        panic!("本文があるはず: {answer:?}");
    };
    assert_eq!(body, ICON);
    assert!(std::ptr::eq(body, rules.icon.as_ref().unwrap().png()));
    let mut lines: Vec<_> = head
        .strip_suffix("\r\n\r\n")
        .unwrap()
        .split("\r\n")
        .collect();
    lines[1..].sort_unstable();
    assert_eq!(
        lines,
        [
            "HTTP/1.1 200 OK",
            "Access-Control-Allow-Headers: *, Authorization",
            "Access-Control-Allow-Methods: GET, HEAD, OPTIONS",
            "Access-Control-Allow-Origin: *",
            "Cache-Control: public, max-age=86400",
            "Connection: close",
            "Content-Length: 12",
            "Content-Type: image/png",
            "X-Content-Type-Options: nosniff",
        ]
    );
    assert_eq!(ask("HEAD"), (Answer::Finished, head));
}

#[test]
fn リクエスト読取前の拒否応答は読取後の拒否応答と同じ形式にする() {
    for (status, before_reading) in [(503, REFUSAL_WHEN_FULL), (429, REFUSAL_FOR_SOURCE)] {
        let mut after_reading = Vec::new();
        write_refusal(&mut after_reading, status, &[CLOSE]).unwrap();
        assert_eq!(before_reading, after_reading);
    }
}

#[test]
fn 接続元を特定できない要求と上限超過の接続元を拒否する() {
    let mut config = Config::default();
    config.server.client_ip_header = "x-real-ip".to_owned();
    config.server.trusted_proxies = vec![IpAddr::from([127, 0, 0, 1])];
    let request =
        |lines: &str| format!("GET / HTTP/1.1\r\nHost: relay.example\r\n{UPGRADE}{lines}\r\n");
    let refused = [
        String::new(),
        "X-Real-IP: 192.0.2.1\r\nX-Real-IP: 192.0.2.2\r\n".to_owned(),
    ];
    for lines in refused {
        let (answer, response) = exchange(&config, &request(&lines));
        assert_eq!(answer, Some(Answer::Finished));
        assert!(response.starts_with("HTTP/1.1 400 "), "{response}");
        assert_readable_from_browsers(&response);
    }

    let rules = rules(&config);
    let mut out = Vec::new();
    let mut seen = None;
    let from_client = request("X-Real-IP: 192.0.2.1\r\n");
    let answer = rules.answer(
        from_client.as_bytes(),
        IpAddr::from([127, 0, 0, 1]).into(),
        |source| {
            seen = Some(source);
            false
        },
        &mut out,
    );
    let reply = answer.unwrap();
    assert_eq!(reply.answer, Answer::Finished);
    let client = IpAddr::from([192, 0, 2, 1]).into();
    assert_eq!(seen, Some(client));
    assert_eq!(reply.visit.source, client);
    assert!(out.starts_with(b"HTTP/1.1 429 "));
    assert_readable_from_browsers(std::str::from_utf8(&out).unwrap());
}

fn only_japan() -> Config {
    let mut config = Config::default();
    config.server.client_ip_header = "x-real-ip".to_owned();
    config.server.trusted_proxies = vec![IpAddr::from([127, 0, 0, 1])];
    config.access.allowed_countries = vec![country("JP")];
    config.access.country_header = "x-country".to_owned();
    config.web.search_page = true;
    config
}

#[test]
fn 許可対象外の国からの要求は種別によらず_403_で拒否する() {
    let (config, _dir) = with_icon(only_japan());
    let from = |country: &str, line: &str, more: &str| {
        let request = format!(
            "{line} HTTP/1.1\r\nHost: relay.example\r\nX-Real-IP: 192.0.2.1\r\n\
             X-Country: {country}\r\n{more}\r\n"
        );
        let (answer, response) = exchange(&config, &request);
        assert!(answer.is_some());
        let status = response.split(' ').nth(1).unwrap().to_owned();
        if status != "101" {
            assert_readable_from_browsers(&response);
            assert!(response.contains("\r\nConnection: close\r\n") || status == "426");
        }
        status
    };
    let nostr_json = "Accept: application/nostr+json\r\n";
    for (line, more, status_in_japan) in [
        ("GET /", UPGRADE, "101"),
        ("GET /", nostr_json, "200"),
        ("HEAD /", nostr_json, "200"),
        ("GET /", "", "426"),
        ("GET /", FROM_A_BROWSER, "200"),
        ("HEAD /", FROM_A_BROWSER, "200"),
        ("GET /icon.png", "", "200"),
        ("HEAD /icon.png", "", "200"),
        ("OPTIONS /icon.png", "", "204"),
        ("GET /other", "", "404"),
        ("GET /other", UPGRADE, "404"),
        ("OPTIONS /", "", "204"),
        ("POST /", "", "405"),
    ] {
        assert_eq!(from("JP", line, more), status_in_japan, "{line} {more}");
        assert_eq!(from("US", line, more), "403", "{line} {more}");
        assert_eq!(from("XX", line, more), "403", "{line} {more}");
    }
}

#[test]
fn 国別制限は接続元特定後かつ接続元カウント前に検証する() {
    let (config, _dir) = with_icon(only_japan());
    let rules = rules(&config);
    for (path, more, status_when_accepted) in [("/", UPGRADE, "101"), (ICON_PATH, "", "200")] {
        let answer = |lines: &str, has_room: bool| {
            let request =
                format!("GET {path} HTTP/1.1\r\nHost: relay.example\r\n{more}{lines}\r\n");
            let mut out = Vec::new();
            let mut is_counted = false;
            let admit = |_| {
                is_counted = true;
                has_room
            };
            let peer = IpAddr::from([127, 0, 0, 1]).into();
            rules.answer(request.as_bytes(), peer, admit, &mut out);
            let response = String::from_utf8(out).unwrap();
            (response.split(' ').nth(1).unwrap().to_owned(), is_counted)
        };
        let from_japan = "X-Real-IP: 192.0.2.1\r\nX-Country: JP\r\n";
        assert_eq!(
            answer(from_japan, true),
            (status_when_accepted.to_owned(), true)
        );
        assert_eq!(answer(from_japan, false), ("429".to_owned(), true));
        let refused = answer("X-Real-IP: 192.0.2.1\r\nX-Country: US\r\n", true);
        assert_eq!(refused, ("403".to_owned(), false));
        let without_source = answer("X-Country: US\r\n", true);
        assert_eq!(without_source, ("400".to_owned(), false));
    }
}

fn with_management() -> (Config, TemporaryDir) {
    let dir = temporary_dir();
    let mut config = Config::default();
    config.nips.nip86 = true;
    config.server.public_url = Some("wss://relay.example".to_owned().try_into().unwrap());
    config.management.admins = vec![[1; 32]];
    config.management.state_file = dir.path().join("management.json");
    (config, dir)
}

fn line_of<'r>(response: &'r str, name: &str) -> Option<&'r str> {
    let (head, _) = response.split_once("\r\n\r\n")?;
    head.split("\r\n")
        .find_map(|line| line.strip_prefix(name)?.strip_prefix(": "))
}

#[test]
fn 管理_api_が有効なときだけ_ルートへの_post_を受け付けると答える() {
    let (config, _dir) = with_management();
    let ask = |config: &Config, line: &str| {
        let request = format!("{line} HTTP/1.1\r\nHost: relay.example\r\n\r\n");
        exchange(config, &request).1
    };
    for (config, methods) in [
        (&config, "GET, HEAD, POST, OPTIONS"),
        (&Config::default(), "GET, HEAD, OPTIONS"),
    ] {
        let preflight = ask(config, "OPTIONS /");
        assert!(preflight.starts_with("HTTP/1.1 204 "));
        let allowed = line_of(&preflight, "Access-Control-Allow-Methods");
        assert_eq!(allowed, Some(methods));
        let headers = line_of(&preflight, "Access-Control-Allow-Headers");
        assert_eq!(headers, Some("*, Authorization"));
        let refused = ask(config, "PUT /");
        assert!(refused.starts_with("HTTP/1.1 405 "));
        assert_eq!(line_of(&refused, "Allow"), Some(methods));
    }
}

#[test]
fn 管理_api_の要求は_本文を読む前に_形式と長さと認証の順に確認する() {
    const TYPE: &str = "Content-Type: application/nostr+json+rpc\r\n";
    let (config, _dir) = with_management();
    let answer = |lines: &str| {
        let request = format!("POST / HTTP/1.1\r\nHost: relay.example\r\n{lines}\r\n");
        let (answer, response) = exchange(&config, &request);
        assert_eq!(answer, Some(Answer::Finished), "{lines}");
        response
    };
    for (lines, status) in [
        (String::new(), "415"),
        (
            "Content-Type: application/json\r\nContent-Length: 2\r\n".to_owned(),
            "415",
        ),
        (format!("{TYPE}{TYPE}Content-Length: 2\r\n"), "415"),
        (TYPE.to_owned(), "411"),
        (
            format!("{TYPE}Content-Length: 2\r\nContent-Length: 2\r\n"),
            "400",
        ),
        (format!("{TYPE}Content-Length: -1\r\n"), "400"),
        (format!("{TYPE}Transfer-Encoding: chunked\r\n"), "501"),
        (
            format!("{TYPE}Content-Length: 2\r\nTransfer-Encoding: chunked\r\n"),
            "501",
        ),
        (format!("{TYPE}Content-Length: 65537\r\n"), "413"),
        (
            format!("{TYPE}Content-Length: 99999999999999999999\r\n"),
            "400",
        ),
        (format!("{TYPE}Content-Length: 65536\r\n"), "401"),
        (format!("{TYPE}Content-Length: 0\r\n"), "401"),
        (format!("{TYPE}{UPGRADE}Content-Length: 0\r\n"), "405"),
        (format!("{UPGRADE}Content-Length: 5\r\n"), "405"),
    ] {
        let response = answer(&lines);
        assert_eq!(response.split(' ').nth(1), Some(status), "{lines}");
        assert_eq!(line_of(&response, "Connection"), Some("close"), "{lines}");
        assert_eq!(
            line_of(&response, "Access-Control-Allow-Headers"),
            Some("*, Authorization")
        );
        let is_challenged = line_of(&response, "WWW-Authenticate").is_some();
        assert_eq!(is_challenged, status == "401", "{lines}");
    }
}

#[test]
fn 認証の失敗の応答からは_理由が分からない() {
    let (config, _dir) = with_management();
    let answer = |authorization: &str| {
        let request = format!(
            "POST / HTTP/1.1\r\nHost: relay.example\r\nContent-Length: 2\r\n\
             Content-Type: application/nostr+json+rpc\r\n{authorization}\r\n"
        );
        exchange(&config, &request).1
    };
    let without = answer("");
    assert!(without.starts_with("HTTP/1.1 401 Unauthorized\r\n"));
    assert!(without.ends_with(r#"{"error":"unauthorized","result":null}"#));
    for authorization in [
        "Authorization: Nostr e30=\r\n",
        "Authorization: Bearer x\r\n",
        "Authorization: Nostr e30=\r\nAuthorization: Nostr e30=\r\n",
    ] {
        assert_eq!(answer(authorization), without, "{authorization}");
    }
}

#[test]
fn 禁止した接続元の要求は種別によらず_403_で拒否する() {
    let mut config = Config::default();
    config.server.client_ip_header = "x-real-ip".to_owned();
    config.server.trusted_proxies = vec![IpAddr::from([127, 0, 0, 1])];
    let rules = rules(&config);
    let blocked = IpAddr::from([192, 0, 2, 1]);
    rules
        .moderation
        .change(|state| state.block_ip(blocked, String::new()))
        .unwrap();
    let ask = |line: &str, address: &str, more: &str| {
        let request =
            format!("{line} HTTP/1.1\r\nHost: relay.example\r\nX-Real-IP: {address}\r\n{more}\r\n");
        let mut out = Vec::new();
        let mut is_counted = false;
        let admit = |_| {
            is_counted = true;
            true
        };
        let peer = IpAddr::from([127, 0, 0, 1]).into();
        rules.answer(request.as_bytes(), peer, admit, &mut out);
        (status_of(&out).unwrap(), is_counted)
    };
    for (line, more, usual) in [
        ("GET /", UPGRADE, 101),
        ("GET /", "Accept: application/nostr+json\r\n", 200),
        ("GET /", "", 426),
    ] {
        assert_eq!(ask(line, "192.0.2.1", more), (403, false), "{line}");
        assert_eq!(ask(line, "::ffff:192.0.2.1", more), (403, false), "{line}");
        assert_eq!(ask(line, "192.0.2.2", more), (usual, true), "{line}");
    }
}
