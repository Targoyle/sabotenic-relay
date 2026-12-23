use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::json;
use sha2::{Digest as _, Sha256};

use crate::common::{TestRelay, note, now};

const FROM_A_BROWSER: &str = "GET /?q=nostr HTTP/1.1\r\nHost: relay.example\r\n\
    Accept: text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8\r\n\r\n";

fn split(response: &str) -> (&str, BTreeMap<String, &str>, &str) {
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    let (status, headers) = head.split_once("\r\n").unwrap();
    let headers = headers
        .split("\r\n")
        .map(|line| line.split_once(": ").unwrap())
        .map(|(name, value)| (name.to_ascii_lowercase(), value))
        .collect();
    (status, headers, body)
}

fn hash_of_only(element: &str, page: &str) -> String {
    let start = page.find(&format!("<{element}>")).unwrap() + element.len() + 2;
    let end = page.rfind(&format!("</{element}>")).unwrap();
    let digest = Sha256::digest(&page.as_bytes()[start..end]);
    format!("'sha256-{}'", STANDARD.encode(digest))
}

#[test]
fn ブラウザーで開くと_検索のページを_中身に合う制限と一緒に返す() {
    let relay = TestRelay::start(|config| config.web.search_page = true);
    let response = relay.http(FROM_A_BROWSER);
    let (status, headers, page) = split(&response);
    assert_eq!(status, "HTTP/1.1 200 OK");
    assert!(page.starts_with("<!doctype html>\n<html lang=\"ja\">"));
    assert!(page.ends_with("</html>\n"));
    assert_eq!(headers["content-length"], page.len().to_string());
    for (name, value) in [
        ("content-type", "text/html; charset=utf-8"),
        ("x-content-type-options", "nosniff"),
        ("referrer-policy", "no-referrer"),
        ("x-frame-options", "DENY"),
        ("cache-control", "private, max-age=300"),
        ("vary", "Accept, Upgrade"),
        ("connection", "close"),
        ("access-control-allow-origin", "*"),
    ] {
        assert_eq!(headers[name], value, "{name}");
    }

    let policy: BTreeMap<&str, &str> = headers["content-security-policy"]
        .split("; ")
        .map(|directive| directive.split_once(' ').unwrap())
        .collect();
    let script = hash_of_only("script", page);
    let style = hash_of_only("style", page);
    let expected = BTreeMap::from([
        ("default-src", "'none'"),
        ("script-src", script.as_str()),
        ("style-src", style.as_str()),
        ("img-src", "'self'"),
        ("base-uri", "'none'"),
        ("form-action", "'none'"),
        ("frame-ancestors", "'none'"),
        (
            "connect-src",
            "'self' ws://relay.example wss://relay.example",
        ),
    ]);
    assert_eq!(policy, expected);
}

#[test]
fn 検索ページを返すリレーでも同一_url_で_nip_11_とイベントを返す() {
    let relay = TestRelay::start(|config| config.web.search_page = true);
    let response = relay
        .http("GET / HTTP/1.1\r\nHost: relay.example\r\nAccept: application/nostr+json\r\n\r\n");
    let (status, headers, body) = split(&response);
    assert_eq!(status, "HTTP/1.1 200 OK");
    assert_eq!(headers["content-type"], "application/nostr+json");
    let information: serde_json::Value = serde_json::from_str(body).unwrap();
    assert_eq!(information["name"], "sabotenic-relay");

    let mut client = relay
        .try_connect_with(&[("Accept", "text/html")])
        .unwrap_or_else(|status| panic!("接続できない（{status}）"));
    client.publish_accepted(&note(1, now(), "x"));
    assert_eq!(client.query("s", json!({"kinds": [1]})).len(), 1);
}

#[test]
fn 既定の設定では_ブラウザーで開いても_検索のページを返さない() {
    let relay = TestRelay::start(|_| {});
    let response = relay.http(FROM_A_BROWSER);
    let (status, _, body) = split(&response);
    assert_eq!(status, "HTTP/1.1 426 Upgrade Required");
    assert!(!body.contains("<html"));
}
