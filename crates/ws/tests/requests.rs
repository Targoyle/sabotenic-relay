use sabotenic_ws::{
    BodyLengthError, DEFAULT_MAX_HEAD_BYTES, MAX_HEADERS, Request, RequestError, SingleHeader,
    Upgrade, UpgradeError, parse_request, write_response,
};

const VALID: &[(&str, &str)] = &[
    ("Host", "server.example.com"),
    ("Upgrade", "websocket"),
    ("Connection", "Upgrade"),
    ("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ=="),
    ("Origin", "http://example.com"),
    ("Sec-WebSocket-Protocol", "chat, superchat"),
    ("Sec-WebSocket-Version", "13"),
];

type Headers<'a> = Vec<(&'a str, &'a str)>;

fn head(request_line: &str, headers: &[(&str, &str)]) -> Vec<u8> {
    let mut out = format!("{request_line}\r\n");
    for (name, value) in headers {
        out += &format!("{name}: {value}\r\n");
    }
    out += "\r\n";
    out.into_bytes()
}

fn head_with_host(request_line: &str, headers: &[(&str, &str)]) -> Vec<u8> {
    head(request_line, &[&[("Host", "a")], headers].concat())
}

fn parse(bytes: &[u8]) -> Request<'_> {
    parse_request(bytes, DEFAULT_MAX_HEAD_BYTES)
        .unwrap()
        .expect("リクエストヘッダーが終端まで揃っているはず")
}

fn upgrade(request_line: &str, headers: &[(&str, &str)]) -> Result<Option<Upgrade>, UpgradeError> {
    parse(&head(request_line, headers)).upgrade()
}

fn replaced<'a>(name: &str, value: Option<&'a str>) -> Headers<'a> {
    VALID
        .iter()
        .filter_map(|&(found, original)| {
            if found == name {
                value.map(|value| (found, value))
            } else {
                Some((found, original))
            }
        })
        .collect()
}

#[test]
fn accepts_the_rfc_example() {
    let bytes = head("GET /chat HTTP/1.1", VALID);
    let request = parse(&bytes);
    assert_eq!(request.method(), "GET");
    assert_eq!(request.path(), "/chat");
    assert_eq!(request.minor_version(), 1);
    assert_eq!(request.head_len(), bytes.len());
    assert_eq!(request.host(), Some(&b"server.example.com"[..]));
    assert_eq!(request.origin(), Some(&b"http://example.com"[..]));
    let protocols: Vec<_> = request.subprotocols().collect();
    assert_eq!(protocols, ["chat", "superchat"]);

    let upgrade = request.upgrade().unwrap().unwrap();
    assert_eq!(upgrade.accept(), b"s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
    let mut out = Vec::new();
    upgrade
        .write_response(&mut out, &[("Sec-WebSocket-Protocol", "chat")])
        .unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "HTTP/1.1 101 Switching Protocols\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\
         Sec-WebSocket-Protocol: chat\r\n\r\n"
    );
}

#[test]
fn names_and_tokens_ignore_case() {
    let headers = [
        ("HOST", "a"),
        ("upgrade", "h2c, WebSocket"),
        ("CONNECTION", "keep-alive"),
        ("Connection", "foo ,\tUPGRADE"),
        ("sec-websocket-KEY", "dGhlIHNhbXBsZSBub25jZQ=="),
        ("SEC-WEBSOCKET-VERSION", " 13 "),
    ];
    assert!(matches!(upgrade("GET / HTTP/1.1", &headers), Ok(Some(_))));
}

#[test]
fn plain_http_requests_are_not_upgrades() {
    let request_line = "GET /?a=1?b HTTP/1.1";
    let headers = [
        ("Host", "a"),
        ("Accept", "text/html, Application/Nostr+JSON;q=0.9"),
        ("User-Agent", "ua"),
        ("Upgrade", "h2c"),
    ];
    let bytes = head(request_line, &headers);
    let request = parse(&bytes);
    assert_eq!(request.upgrade(), Ok(None));
    assert!(request.accepts("application/nostr+json"));
    assert!(!request.accepts("application/json"));
    assert_eq!(request.path(), "/");
    assert_eq!(request.query(), Some("a=1?b"));
    assert_eq!(request.user_agent(), Some(&b"ua"[..]));
    assert_eq!(request.accept().count(), 1);

    let bytes = head_with_host(request_line, &[("Accept", "*/*")]);
    assert!(!parse(&bytes).accepts("application/nostr+json"));
}

#[test]
fn request_targets() {
    for (target, path, query) in [
        ("/a/b", "/a/b", None),
        ("/a?", "/a", Some("")),
        ("/a?u=http://b/c", "/a", Some("u=http://b/c")),
        ("/a://b", "/a://b", None),
        ("http://host/a?b", "/a", Some("b")),
        ("http://host", "/", None),
        ("http://host?b", "/", Some("b")),
        ("*", "*", None),
    ] {
        let bytes = head_with_host(&format!("OPTIONS {target} HTTP/1.1"), &[]);
        let request = parse(&bytes);
        assert_eq!(request.target(), target);
        assert_eq!((request.path(), request.query()), (path, query), "{target}");
    }
}

#[test]
fn addresses_from_the_front_are_raw_values() {
    let bytes = head_with_host(
        "GET / HTTP/1.1",
        &[
            ("X-Forwarded-For", "198.51.100.1, 198.51.100.2"),
            ("x-forwarded-for", "198.51.100.3"),
            ("X-Real-IP", " 198.51.100.4\t"),
            ("CF-Connecting-IP", "2001:db8::1"),
            ("Forwarded", "for=198.51.100.5;proto=https"),
            ("True-Client-IP", "198.51.100.6"),
            ("X-Twice", "1"),
            ("X-Twice", "2"),
        ],
    );
    let request = parse(&bytes);
    let forwarded_for: Vec<_> = request.x_forwarded_for().collect();
    assert_eq!(
        forwarded_for,
        [&b"198.51.100.1, 198.51.100.2"[..], b"198.51.100.3"]
    );
    assert_eq!(request.x_real_ip(), SingleHeader::One(b"198.51.100.4"));
    assert_eq!(
        request.cf_connecting_ip(),
        SingleHeader::One(b"2001:db8::1")
    );
    assert_eq!(request.forwarded().count(), 1);
    assert_eq!(
        request.unique_header("true-client-ip"),
        SingleHeader::One(b"198.51.100.6")
    );
    assert_eq!(request.header("x-twice"), Some(&b"1"[..]));
    assert_eq!(request.unique_header("x-twice"), SingleHeader::Duplicate);
    assert_eq!(request.unique_header("x-absent"), SingleHeader::Missing);
    let twice: Vec<_> = request.header_values("X-TWICE").collect();
    assert_eq!(twice, [b"1", b"2"]);
    assert_eq!(request.header("x-absent"), None);
    assert_eq!(request.headers().count(), 9);
}

#[test]
fn missing_and_duplicated_client_addresses_are_told_apart() {
    let bytes = head_with_host("GET / HTTP/1.1", &[]);
    let request = parse(&bytes);
    assert_eq!(request.cf_connecting_ip(), SingleHeader::Missing);
    assert_eq!(request.x_real_ip(), SingleHeader::Missing);
    assert_eq!(request.last_x_forwarded_for(), SingleHeader::Missing);

    let bytes = head_with_host(
        "GET / HTTP/1.1",
        &[
            ("CF-Connecting-IP", "198.51.100.1"),
            ("cf-connecting-ip", "198.51.100.2"),
            ("X-Real-IP", "198.51.100.1"),
            ("X-REAL-IP", "198.51.100.2"),
        ],
    );
    let request = parse(&bytes);
    assert_eq!(request.cf_connecting_ip(), SingleHeader::Duplicate);
    assert_eq!(request.x_real_ip(), SingleHeader::Duplicate);
}

#[test]
fn the_last_x_forwarded_for_line_decides_and_its_rightmost_value_wins() {
    for (lines, expected) in [
        (vec!["198.51.100.1"], &b"198.51.100.1"[..]),
        (vec!["spoofed, 198.51.100.1 "], b"198.51.100.1"),
        (vec!["spoofed", "198.51.100.1"], b"198.51.100.1"),
        (
            vec!["spoofed, spoofed", "spoofed,198.51.100.1"],
            b"198.51.100.1",
        ),
        (vec!["spoofed,"], b""),
        (vec!["spoofed", ""], b""),
    ] {
        let headers: Headers = lines
            .iter()
            .map(|&line| ("X-Forwarded-For", line))
            .collect();
        let bytes = head_with_host("GET / HTTP/1.1", &headers);
        assert_eq!(
            parse(&bytes).last_x_forwarded_for(),
            SingleHeader::One(expected),
            "{lines:?}"
        );
    }
}

#[test]
fn every_http_1_1_request_needs_exactly_one_host() {
    let host = |value| ("Host", value);
    for (version, headers, accepted) in [
        ("1.1", vec![host("a")], true),
        ("1.1", vec![host("")], true),
        ("1.1", vec![], false),
        ("1.1", vec![host("a"), ("host", "a")], false),
        ("1.0", vec![host("a")], true),
        ("1.0", vec![], true),
        ("1.0", vec![host("a"), host("b")], false),
    ] {
        let bytes = head(&format!("GET / HTTP/{version}"), &headers);
        let result = parse_request(&bytes, DEFAULT_MAX_HEAD_BYTES);
        if accepted {
            assert!(matches!(result, Ok(Some(_))), "{version} {headers:?}");
        } else {
            let error = result.unwrap_err();
            assert_eq!(error, RequestError::Host, "{version} {headers:?}");
            assert_eq!(error.status(), 400);
        }
    }
}

#[test]
fn upgrades_that_announce_a_body_are_rejected() {
    for (name, value, accepted) in [
        ("Content-Length", "0", true),
        ("Content-Length", "20", false),
        ("content-length", "00", false),
        ("Content-Length", "", false),
        ("Content-Length", "0, 5", false),
        ("Content-Length", "+0", false),
        ("Transfer-Encoding", "chunked", false),
        ("transfer-encoding", "identity", false),
        ("Transfer-Encoding", "", false),
    ] {
        let headers = [VALID, &[(name, value)]].concat();
        let result = upgrade("GET / HTTP/1.1", &headers);
        if accepted {
            assert!(matches!(result, Ok(Some(_))), "{name}: {value}");
        } else {
            assert_eq!(result, Err(UpgradeError::Body), "{name}: {value}");
        }
    }
    let hidden_in_second_line =
        [VALID, &[("Content-Length", "0"), ("Content-Length", "5")]].concat();
    assert_eq!(
        upgrade("GET / HTTP/1.1", &hidden_in_second_line),
        Err(UpgradeError::Body)
    );
}

#[test]
fn body_length_is_one_plain_number() {
    use BodyLengthError::{Invalid, Missing, TransferEncoding};
    const LENGTH: &str = "Content-Length";
    type Headers = &'static [(&'static str, &'static str)];
    let cases: [(Headers, Result<u64, BodyLengthError>); 16] = [
        (&[(LENGTH, "0")], Ok(0)),
        (&[("content-length", "65536")], Ok(65536)),
        (&[(LENGTH, "18446744073709551615")], Ok(u64::MAX)),
        (&[(LENGTH, "18446744073709551616")], Err(Invalid)),
        (&[(LENGTH, "")], Err(Invalid)),
        (&[(LENGTH, "+5")], Err(Invalid)),
        (&[(LENGTH, "-5")], Err(Invalid)),
        (&[(LENGTH, "0x5")], Err(Invalid)),
        (&[(LENGTH, "5 5")], Err(Invalid)),
        (&[(LENGTH, "5, 5")], Err(Invalid)),
        (&[(LENGTH, "5"), (LENGTH, "5")], Err(Invalid)),
        (&[], Err(Missing)),
        (&[("Transfer-Encoding", "chunked")], Err(TransferEncoding)),
        (&[("Transfer-Encoding", "")], Err(TransferEncoding)),
        (
            &[(LENGTH, "5"), ("Transfer-Encoding", "chunked")],
            Err(TransferEncoding),
        ),
        (
            &[("transfer-encoding", "identity"), (LENGTH, "5")],
            Err(TransferEncoding),
        ),
    ];
    for (headers, expected) in cases {
        let bytes = head_with_host("POST / HTTP/1.1", headers);
        assert_eq!(parse(&bytes).body_length(), expected, "{headers:?}");
    }
    let statuses = [TransferEncoding, Missing, Invalid].map(BodyLengthError::status);
    assert_eq!(statuses, [501, 411, 400]);
}

#[test]
fn media_type_of_the_body_must_be_given_once() {
    const TYPE: &str = "Content-Type";
    let cases: [(&[(&str, &str)], bool); 8] = [
        (&[(TYPE, "application/nostr+json+rpc")], true),
        (
            &[(TYPE, "Application/Nostr+JSON+RPC ; charset=utf-8")],
            true,
        ),
        (&[(TYPE, "application/nostr+json")], false),
        (&[(TYPE, "text/plain; x=application/nostr+json+rpc")], false),
        (&[(TYPE, "application/nostr+json+rpc, text/plain")], false),
        (
            &[(TYPE, "application/nostr+json+rpc"), (TYPE, "text/plain")],
            false,
        ),
        (&[("Accept", "application/nostr+json+rpc")], false),
        (&[], false),
    ];
    for (headers, expected) in cases {
        let bytes = head_with_host("POST / HTTP/1.1", headers);
        let has_it = parse(&bytes).has_media_type("application/nostr+json+rpc");
        assert_eq!(has_it, expected, "{headers:?}");
    }
}

#[test]
fn only_http_1_1_requests_can_expect_continue() {
    let expects = |request_line: &str, headers: &[(&str, &str)]| {
        parse(&head_with_host(request_line, headers)).expects_continue()
    };
    let expect = [("Expect", "100-Continue")];
    assert!(expects("POST / HTTP/1.1", &expect));
    assert!(!expects("POST / HTTP/1.0", &expect));
    assert!(!expects("POST / HTTP/1.1", &[("Expect", "x")]));
    assert!(!expects("POST / HTTP/1.1", &[]));
}

#[test]
fn bare_line_feeds_and_leading_blank_lines_are_accepted() {
    for bytes in [
        &b"GET / HTTP/1.1\nHost: a\n\n"[..],
        b"GET / HTTP/1.1\r\nHost: a\n\r\n",
        b"\r\nGET / HTTP/1.1\r\nHost: a\r\n\r\n",
        b"\n\r\n\nGET / HTTP/1.1\r\nHost: a\r\n\r\n",
    ] {
        let followed = [bytes, b"next"].concat();
        let request = parse(&followed);
        assert_eq!(request.path(), "/");
        assert_eq!(request.host(), Some(&b"a"[..]));
        assert_eq!(request.head_len(), bytes.len());
    }
    let only_blank_lines = [b'\n'; 100];
    assert_eq!(
        parse_request(&only_blank_lines, 100).unwrap_err(),
        RequestError::HeadTooLarge
    );
}

#[test]
fn bare_carriage_returns_are_rejected() {
    for bytes in [
        &b"GET / HTTP/1.1\rHost: a\r\r"[..],
        b"GET / HTTP/1.1\r\nHost: a\rX: b\r\n\r\n",
        b"\rGET / HTTP/1.1\r\nHost: a\r\n\r\n",
    ] {
        assert_eq!(
            parse_request(bytes, DEFAULT_MAX_HEAD_BYTES).unwrap_err(),
            RequestError::Malformed
        );
    }
}

#[test]
fn each_missing_condition_has_its_own_error() {
    use UpgradeError as E;
    let get = "GET / HTTP/1.1";
    let with = |extra: (&'static str, &'static str)| [VALID, &[extra]].concat();
    let cases: Vec<(&str, Headers, E, u16)> = vec![
        ("POST / HTTP/1.1", VALID.to_vec(), E::Method, 405),
        ("GET / HTTP/1.0", VALID.to_vec(), E::HttpVersion, 400),
        (get, replaced("Upgrade", None), E::MissingUpgrade, 426),
        (
            get,
            replaced("Connection", Some("keep-alive")),
            E::MissingConnection,
            400,
        ),
        (get, replaced("Connection", None), E::MissingConnection, 400),
        (get, with(("Content-Length", "20")), E::Body, 400),
        (
            get,
            replaced("Sec-WebSocket-Version", Some("8")),
            E::Version,
            426,
        ),
        (
            get,
            replaced("Sec-WebSocket-Version", None),
            E::Version,
            426,
        ),
        (get, replaced("Sec-WebSocket-Key", None), E::Key, 400),
        (
            get,
            with(("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==")),
            E::Key,
            400,
        ),
        (
            get,
            with(("Sec-WebSocket-Extensions", "a b")),
            E::Extensions,
            400,
        ),
    ];
    for (request_line, headers, error, status) in cases {
        assert_eq!(upgrade(request_line, &headers), Err(error), "{headers:?}");
        assert_eq!(error.status(), status, "{error:?}");
        let mut out = Vec::new();
        write_response(&mut out, error.status(), error.headers(), b"").unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.starts_with(&format!("HTTP/1.1 {status} ")), "{text}");
        assert_eq!(
            text.contains("\r\nSec-WebSocket-Version: 13\r\n"),
            status == 426
        );
    }
}

#[test]
fn key_must_be_sixteen_bytes_of_base64() {
    for (key, valid) in [
        ("AAAAAAAAAAAAAAAAAAAAAA==", true),
        ("AAAAAAAAAAAAAAAAAAAAAB==", true),
        ("", false),
        ("AAAAAAAAAAAAAAAAAAAAAA", false),
        ("AAAAAAAAAAAAAAAAAAAA", false),
        ("AAAAAAAAAAAAAAAAAAAAAAA=", false),
        ("AAAAAAAAAAAAAAAAAAAAAAAA", false),
        ("AAAAAAAAAAAAAAAAAAAAA-==", false),
        ("AAAAAAAAAAAAAAAAAAAAAA==AAAA", false),
    ] {
        let headers = replaced("Sec-WebSocket-Key", Some(key));
        let result = upgrade("GET / HTTP/1.1", &headers);
        assert_eq!(result.is_ok(), valid, "{key:?}");
        if !valid {
            assert_eq!(result, Err(UpgradeError::Key));
        }
    }
}

#[test]
fn deflate_offers_span_several_headers() {
    let bytes = head_with_host(
        "GET / HTTP/1.1",
        &[
            ("Sec-WebSocket-Extensions", "x-other"),
            (
                "Sec-WebSocket-Extensions",
                "permessage-deflate; client_max_window_bits",
            ),
            ("Sec-WebSocket-Extensions", "permessage-deflate"),
        ],
    );
    assert_eq!(parse(&bytes).deflate_offers().count(), 2);
}

#[test]
fn incomplete_heads_need_more_bytes() {
    let mut bytes = head("GET /chat HTTP/1.1", VALID);
    let head_len = bytes.len();
    for len in 0..head_len {
        let result = parse_request(&bytes[..len], DEFAULT_MAX_HEAD_BYTES);
        assert!(matches!(result, Ok(None)), "len={len}");
    }
    bytes.extend(b"\x81\x80\0\0\0\0");
    assert_eq!(parse(&bytes).head_len(), head_len);
}

#[test]
fn head_size_is_limited() {
    let bytes = head_with_host("GET / HTTP/1.1", &[("A", "b")]);
    assert!(matches!(parse_request(&bytes, bytes.len()), Ok(Some(_))));
    assert_eq!(
        parse_request(&bytes, bytes.len() - 1).unwrap_err(),
        RequestError::HeadTooLarge
    );
    let endless = [b'a'; 100];
    assert!(matches!(parse_request(&endless[..99], 100), Ok(None)));
    assert_eq!(
        parse_request(&endless, 100).unwrap_err(),
        RequestError::HeadTooLarge
    );
    assert_eq!(
        parse_request(b"", 0).unwrap_err(),
        RequestError::HeadTooLarge
    );
}

#[test]
fn malformed_heads_are_rejected() {
    use RequestError as E;
    let host_and_others = |others| head_with_host("GET / HTTP/1.1", &vec![("A", "b"); others]);
    assert_eq!(
        parse(&host_and_others(MAX_HEADERS - 1)).headers().count(),
        MAX_HEADERS
    );
    let too_many = host_and_others(MAX_HEADERS);
    let cases: [(&[u8], E, u16); 7] = [
        (&too_many, E::TooManyHeaders, 431),
        (b"GET / HTTP/2.0\r\n\r\n", E::UnsupportedVersion, 505),
        (b"\x16\x03\x01\x02\x00", E::Malformed, 400),
        (b"GET / HTTP/1.1\r\nA b\r\n\r\n", E::Malformed, 400),
        (b"GET / HTTP/1.1\r\nA: \0\r\n\r\n", E::Malformed, 400),
        (b"GET / HTTP/1.1\r\nA: b\r\n c\r\n\r\n", E::Malformed, 400),
        (b"GET / HTTP/1.1\r\nA : b\r\n\r\n", E::Malformed, 400),
    ];
    for (bytes, error, status) in cases {
        assert_eq!(
            parse_request(bytes, DEFAULT_MAX_HEAD_BYTES).unwrap_err(),
            error
        );
        assert_eq!(error.status(), status);
    }
}
