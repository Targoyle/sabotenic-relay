use std::io::{Read, Write};
use std::net::IpAddr;
use std::path::PathBuf;
use std::process::Command;

use sabotenic_geoip::CountryCode;
use sabotenic_relay::config::{Config, ConfigError};
use sabotenic_relay::{Relay, StartError};
use serde_json::json;
use tempfile::TempDir;

use crate::common::{TestRelay, small_config, temporary_dir};

const LARGEST: usize = 262_144;

fn png_of(len: usize) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    bytes.extend((bytes.len()..len).map(|at| (at % 251) as u8));
    bytes
}

fn icon_file(bytes: &[u8]) -> (TempDir, PathBuf) {
    let dir = temporary_dir();
    let path = dir.path().join("relay.png");
    std::fs::write(&path, bytes).unwrap();
    (dir, path)
}

fn ask(relay: &TestRelay, line: &str, headers: &str) -> (String, Vec<u8>) {
    let mut stream = relay.dial();
    let request = format!("{line} HTTP/1.1\r\nHost: relay.example\r\n{headers}\r\n");
    stream.write_all(request.as_bytes()).unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).unwrap();
    let head_len = response
        .windows(4)
        .position(|bytes| bytes == b"\r\n\r\n")
        .unwrap();
    let body = response.split_off(head_len + 4);
    (String::from_utf8(response).unwrap(), body)
}

#[test]
fn アイコンを設定すると_検索ページがそれを指し_favicon_ico_は_404_のままにする() {
    let (_dir, path) = icon_file(&png_of(100));
    let relay = TestRelay::start(|config| {
        config.web.search_page = true;
        config.web.icon = path;
    });
    let (head, body) = ask(&relay, "GET /", "Accept: text/html\r\n");
    let page = String::from_utf8(body).unwrap();
    assert!(head.contains("; img-src 'self'; "), "{head}");
    assert!(head.contains(&format!("\r\nContent-Length: {}\r\n", page.len())));
    let (_, after_href) = page.split_once("<link rel=\"icon\" href=\"").unwrap();
    let (linked, _) = after_href.split_once('"').unwrap();
    let (head, body) = ask(&relay, &format!("GET {linked}"), "");
    assert!(head.starts_with("HTTP/1.1 200 OK\r\n"), "{head}");
    assert_eq!(body, png_of(100));
    let (head, _) = ask(&relay, "GET /favicon.ico", "");
    assert!(head.starts_with("HTTP/1.1 404 "), "{head}");
}

#[test]
fn 起動時に読んだアイコンを_ファイルを消したあとも_全部のワーカーから返す() {
    let png = png_of(LARGEST);
    let (_dir, path) = icon_file(&png);
    let relay = TestRelay::start(|config| config.web.icon = path.clone());
    std::fs::remove_file(path).unwrap();
    for _ in 0..6 {
        let (head, body) = ask(&relay, "GET /icon.png", "");
        assert!(head.starts_with("HTTP/1.1 200 OK\r\n"), "{head}");
        for line in [
            "Content-Type: image/png",
            "Content-Length: 262144",
            "X-Content-Type-Options: nosniff",
            "Cache-Control: public, max-age=86400",
            "Access-Control-Allow-Origin: *",
            "Connection: close",
        ] {
            assert!(head.contains(&format!("\r\n{line}\r\n")), "{line}: {head}");
        }
        assert!(body == png);
        assert_eq!(ask(&relay, "HEAD /icon.png", ""), (head, Vec::new()));
    }
    relay.connect().query("s", json!({"limit": 0}));
}

#[test]
fn アイコンを設定しなければ_404_を返す() {
    let relay = TestRelay::start(|_| {});
    let (head, body) = ask(&relay, "GET /icon.png", "");
    assert!(head.starts_with("HTTP/1.1 404 "), "{head}");
    assert!(body.is_empty());
}

#[test]
fn アイコンにも_接続元と国の確認と_接続元ごとの上限を当てはめる() {
    let (_dir, path) = icon_file(&png_of(100));
    let relay = TestRelay::start(|config| {
        config.server.client_ip_header = "x-real-ip".to_owned();
        config.server.trusted_proxies = vec![IpAddr::from([127, 0, 0, 1])];
        config.access.allowed_countries = vec![CountryCode::from_letters(b"JP").unwrap()];
        config.access.country_header = "x-country".to_owned();
        config.limits.max_connections_per_ip = 1;
        config.web.icon = path;
    });
    let status = |headers: &str| {
        let (head, body) = ask(&relay, "GET /icon.png", headers);
        let status = head.split(' ').nth(1).unwrap().to_owned();
        assert_eq!(body.is_empty(), status != "200", "{head}");
        status
    };
    assert_eq!(status("X-Country: JP\r\n"), "400");
    assert_eq!(status("X-Real-IP: 192.0.2.1\r\n"), "403");
    assert_eq!(status("X-Real-IP: 192.0.2.1\r\nX-Country: US\r\n"), "403");
    assert_eq!(status("X-Real-IP: 192.0.2.1\r\nX-Country: JP\r\n"), "200");
    let _connected = relay
        .try_connect_with(&[("X-Real-IP", "192.0.2.2"), ("X-Country", "JP")])
        .unwrap_or_else(|status| panic!("接続できない（{status}）"));
    assert_eq!(status("X-Real-IP: 192.0.2.2\r\nX-Country: JP\r\n"), "429");
}

#[test]
fn 使えないアイコンのファイルでは_起動しない() {
    let start = |icon: PathBuf| {
        let dir = temporary_dir();
        let mut config: Config = small_config(dir.path());
        config.web.icon = icon;
        let started = Relay::start(config);
        assert_eq!(dir.path().join("db").exists(), started.is_ok());
        started.map(|relay| relay.stop().unwrap())
    };
    let (dir, path) = icon_file(&png_of(LARGEST));
    start(path.clone()).unwrap();
    for bytes in [png_of(LARGEST + 1), b"GIF89a".to_vec(), Vec::new()] {
        std::fs::write(&path, bytes).unwrap();
        let error = start(path.clone()).unwrap_err();
        assert!(
            matches!(error, StartError::Config(ConfigError::Icon(_))),
            "{error}"
        );
    }
    for path in [dir.path().join("missing.png"), dir.path().to_owned()] {
        let error = start(path).unwrap_err();
        assert!(
            matches!(error, StartError::Config(ConfigError::Icon(_))),
            "{error}"
        );
    }
}

#[test]
fn 不正なアイコンファイルは設定検証時も起動時も設定エラーとして終了する() {
    let (dir, path) = icon_file(b"GIF89a");
    let settings = "[storage]\npath = \"relay.toml\"\n[web]\nicon = \"relay.png\"\n";
    std::fs::write(dir.path().join("relay.toml"), settings).unwrap();
    let run = |more: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_sabotenic-relay"))
            .args(["--config", "relay.toml"])
            .args(more)
            .current_dir(dir.path())
            .output()
            .unwrap()
    };
    for more in [&["--check-config"][..], &[]] {
        let output = run(more);
        let message = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(2), "{more:?}: {message}");
        assert!(message.contains("web.icon"), "{message}");
        assert!(message.contains("relay.png"), "{message}");
    }
    std::fs::write(path, png_of(100)).unwrap();
    assert!(run(&["--check-config"]).status.success());
}
