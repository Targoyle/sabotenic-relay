use std::net::IpAddr;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use sabotenic_geoip::CountryCode;
use sabotenic_geoip::compose::{Composer, RecordSize};
use sabotenic_relay::config::Config;
use sabotenic_relay::{Relay, StartError};
use serde_json::json;
use tempfile::TempDir;

use crate::common::{TestRelay, small_config, temporary_dir};

const IN_JAPAN: &str = "192.0.2.1";
const ABROAD: &str = "198.51.100.1";
const NOT_LISTED: &str = "203.0.113.1";

fn country(code: &str) -> CountryCode {
    CountryCode::from_letters(code.as_bytes()).unwrap()
}

fn database_file() -> (TempDir, PathBuf) {
    let dir = temporary_dir();
    let path = dir.path().join("country.mmdb");
    let database = Composer::new(RecordSize::Bits24)
        .country(IN_JAPAN.parse().unwrap(), 24, country("JP"))
        .country(ABROAD.parse().unwrap(), 24, country("US"))
        .compose();
    std::fs::write(&path, database).unwrap();
    (dir, path)
}

fn behind_proxy(config: &mut Config) {
    config.server.client_ip_header = "x-real-ip".to_owned();
    config.server.trusted_proxies = vec![IpAddr::from([127, 0, 0, 1])];
    config.access.allowed_countries = vec![country("JP")];
}

#[test]
fn ヘッダーとデータベースの両方が許可対象国と判定した接続のみ受理する() {
    let (_dir, path) = database_file();
    let relay = TestRelay::start(|config| {
        behind_proxy(config);
        config.access.country_header = "x-country".to_owned();
        config.access.geoip_database = path;
    });
    let connect = |address: &str, country: &str| {
        relay
            .try_connect_with(&[("X-Real-IP", address), ("X-Country", country)])
            .map(|mut client| client.query("s", json!({"limit": 0})).len())
    };
    assert_eq!(connect(IN_JAPAN, "JP"), Ok(0));
    for (address, country) in [
        (IN_JAPAN, "US"),
        (IN_JAPAN, "XX"),
        (ABROAD, "JP"),
        (NOT_LISTED, "JP"),
    ] {
        assert_eq!(connect(address, country), Err(403), "{address} {country}");
    }

    let information = |address: &str| {
        relay.http(&format!(
            "GET / HTTP/1.1\r\nHost: relay.example\r\nX-Real-IP: {address}\r\n\
             X-Country: JP\r\nAccept: application/nostr+json\r\n\r\n"
        ))
    };
    assert!(information(IN_JAPAN).starts_with("HTTP/1.1 200 "));
    let refused = information(ABROAD);
    assert!(
        refused.starts_with("HTTP/1.1 403 Forbidden\r\n"),
        "{refused}"
    );
    assert!(refused.contains("\r\nAccess-Control-Allow-Origin: *\r\n"));
    assert!(!refused.contains("sabotenic-relay"));
}

#[test]
fn 国別制限で拒否した接続は接続元カウントに残らない() {
    let relay = TestRelay::start(|config| {
        behind_proxy(config);
        config.access.country_header = "x-country".to_owned();
        config.limits.max_connections_per_ip = 1;
    });
    let connect =
        |country: &str| relay.try_connect_with(&[("X-Real-IP", IN_JAPAN), ("X-Country", country)]);
    for _ in 0..5 {
        assert_eq!(connect("US").err(), Some(403));
    }
    let _accepted = connect("JP").unwrap_or_else(|status| panic!("接続できない（{status}）"));
    assert_eq!(connect("US").err(), Some(403));
    assert_eq!(connect("JP").err(), Some(429));
}

#[test]
fn 読めないか_受け入れる国の無いデータベースでは_起動しない() {
    let (dir, path) = database_file();
    let start = |path: PathBuf, allowed: &str| {
        let mut config = small_config(dir.path());
        behind_proxy(&mut config);
        config.access.allowed_countries = vec![country(allowed)];
        config.access.geoip_database = path;
        Relay::start(config)
    };
    let broken = dir.path().join("broken.mmdb");
    let good = std::fs::read(&path).unwrap();
    std::fs::write(&broken, &good[..good.len() - 1]).unwrap();
    for (path, allowed) in [
        (dir.path().join("missing.mmdb"), "JP"),
        (dir.path().to_owned(), "JP"),
        (broken, "JP"),
        (path.clone(), "FR"),
    ] {
        let error = start(path, allowed).unwrap_err();
        assert!(matches!(error, StartError::CountryDatabase(_)), "{error}");
    }
    start(path, "JP").unwrap().stop().unwrap();
}

#[test]
fn データベースの更新を待っていても_すぐに止まる() {
    let (_dir, path) = database_file();
    let mut relay = TestRelay::start(|config| {
        behind_proxy(config);
        config.access.geoip_database = path;
    });
    let started = Instant::now();
    relay.stop();
    assert!(started.elapsed() < Duration::from_secs(4));
}
