use std::net::IpAddr;

use sabotenic_ws::{
    CloseCode, DEFAULT_MAX_HEAD_BYTES, Decoder, DecoderConfig, FrameHeader, Message, OpCode,
    Request, ResponseError, Role, SingleHeader, client, encode_close, encode_header, encode_pong,
    encode_text, parse_request, write_response,
};

fn echo_until_closed(decoder: &mut Decoder, mut input: &mut [u8], out: &mut Vec<u8>) -> bool {
    loop {
        match decoder.decode(&mut input) {
            Ok(None) => return true,
            Ok(Some(Message::Text(text))) => encode_text(out, text),
            Ok(Some(Message::Ping(payload))) => {
                let _ = encode_pong(out, payload);
            }
            Ok(Some(Message::Pong(_))) => {}
            Ok(Some(Message::Close(close))) => {
                encode_close(out, close.map(|close| (close.code, "")));
                return false;
            }
            Ok(Some(Message::Binary(_) | Message::Compressed { .. })) => {
                encode_close(out, Some((CloseCode::UNSUPPORTED_DATA, "text only")));
                return false;
            }
            Err(error) => {
                encode_close(out, Some((error.close_code(), "")));
                return false;
            }
        }
    }
}

#[test]
fn many_connections_share_one_read_buffer() {
    let mut read_buffer = [0u8; 64];
    let mut connections: Vec<(Decoder, Vec<u8>)> = (0..3).map(|_| Default::default()).collect();
    let mut received = Vec::new();
    client::encode_text(&mut received, "hello", [1, 2, 3, 4]);

    for chunk in received.chunks(7) {
        for (decoder, out) in &mut connections {
            let arrived = &mut read_buffer[..chunk.len()];
            arrived.copy_from_slice(chunk);
            assert!(echo_until_closed(decoder, arrived, out));
        }
    }
    for (decoder, out) in &connections {
        assert_eq!(out, b"\x81\x05hello");
        assert_eq!(decoder.heap_bytes(), 0);
    }
}

#[test]
fn a_violation_is_answered_with_its_close_code() {
    let mut out = Vec::new();
    let mut unmasked = *b"\x81\x01a";
    assert!(!echo_until_closed(
        &mut Decoder::default(),
        &mut unmasked,
        &mut out
    ));
    assert_eq!(out, b"\x88\x02\x03\xea");
}

#[test]
fn one_event_body_is_shared_between_subscriptions() {
    let event = r#"{"id":"00","content":"あ"}"#;
    for subscription in ["a", "b"] {
        let before = format!(r#"["EVENT","{subscription}","#);
        let after = "]";
        let len = before.len() + event.len() + after.len();
        let header = encode_header(OpCode::Text, len, true);
        let mut written_at_once = [
            &*header,
            before.as_bytes(),
            event.as_bytes(),
            after.as_bytes(),
        ]
        .concat();

        let mut decoder = Decoder::new(DecoderConfig {
            role: Role::Client,
            ..DecoderConfig::default()
        });
        let expected = format!(r#"["EVENT","{subscription}",{event}]"#);
        assert_eq!(
            decoder.decode(&mut written_at_once.as_mut_slice()),
            Ok(Some(Message::Text(&expected)))
        );
    }
}

const CLOSE: [(&str, &str); 1] = [("Connection", "close")];

const CORS_AND_CLOSE: [(&str, &str); 4] = [
    ("Access-Control-Allow-Origin", "*"),
    ("Access-Control-Allow-Headers", "*"),
    ("Access-Control-Allow-Methods", "GET, OPTIONS"),
    ("Connection", "close"),
];

#[derive(Debug, PartialEq, Eq)]
enum Next {
    ReadMore,
    Open,
    Close,
}

fn on_head(head: &mut Vec<u8>, client_ip_header: &str, out: &mut Vec<u8>) -> Next {
    let (next, head_len, written) = match parse_request(head, DEFAULT_MAX_HEAD_BYTES) {
        Ok(None) => return Next::ReadMore,
        Ok(Some(request)) => {
            let (next, written) = respond(&request, client_ip_header, out);
            (next, request.head_len(), written)
        }
        Err(error) => {
            let written = write_response(out, error.status(), error.headers(), b"");
            (Next::Close, 0, written)
        }
    };
    head.drain(..head_len);
    if written.is_ok() { next } else { Next::Close }
}

fn respond(
    request: &Request<'_>,
    client_ip_header: &str,
    out: &mut Vec<u8>,
) -> (Next, Result<(), ResponseError>) {
    let Some(_client) = client_address(request, client_ip_header) else {
        return (Next::Close, write_response(out, 400, &CLOSE, b""));
    };
    if request.path() != "/" {
        return (Next::Close, write_response(out, 404, &CLOSE, b""));
    }
    match request.upgrade() {
        Ok(Some(upgrade)) => (Next::Open, upgrade.write_response(out, &[])),
        Ok(None) => (Next::Close, respond_to_plain_http(request, out)),
        Err(error) => {
            let written = write_response(out, error.status(), error.headers(), b"");
            (Next::Close, written)
        }
    }
}

fn respond_to_plain_http(request: &Request<'_>, out: &mut Vec<u8>) -> Result<(), ResponseError> {
    match request.method() {
        "OPTIONS" => write_response(out, 204, &CORS_AND_CLOSE, b""),
        "GET" if request.accepts("application/nostr+json") => {
            let content_type = [("Content-Type", "application/nostr+json")];
            let headers = [&content_type[..], &CORS_AND_CLOSE].concat();
            write_response(out, 200, &headers, br#"{"name":"example"}"#)
        }
        _ => write_response(out, 404, &CLOSE, b""),
    }
}

fn client_address(request: &Request<'_>, header: &str) -> Option<IpAddr> {
    let value = match header {
        "x-forwarded-for" => request.last_x_forwarded_for(),
        _ => request.unique_header(header),
    };
    match value {
        SingleHeader::One(value) => std::str::from_utf8(value).ok()?.parse().ok(),
        SingleHeader::Missing | SingleHeader::Duplicate => None,
    }
}

fn answer(request: &str) -> (Next, String) {
    let mut head = request.replace('\n', "\r\n").into_bytes();
    let mut out = Vec::new();
    let next = on_head(&mut head, "x-real-ip", &mut out);
    (next, String::from_utf8(out).unwrap())
}

#[test]
fn only_the_root_path_is_served_and_the_query_is_ignored() {
    let upgrade = |target: &str| {
        answer(&format!(
            "GET {target} HTTP/1.1\nHost: a\nX-Real-IP: 198.51.100.1\nUpgrade: websocket\n\
             Connection: Upgrade\nSec-WebSocket-Version: 13\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\n\n"
        ))
    };
    for target in ["/", "/?a=b", "/?/c", "http://a", "http://a/?b"] {
        let (next, response) = upgrade(target);
        assert_eq!(next, Next::Open, "{target}");
        assert!(response.starts_with("HTTP/1.1 101 "), "{target}");
    }
    for target in ["/a", "//", "/a?b", "/%2f", "http://a/b", "*"] {
        let (next, response) = upgrade(target);
        assert_eq!(next, Next::Close, "{target}");
        assert!(response.starts_with("HTTP/1.1 404 "), "{target}");
    }
}

#[test]
fn relay_information_and_preflight_carry_the_three_cors_headers() {
    for (request_line, status) in [("GET / HTTP/1.1", "200"), ("OPTIONS / HTTP/1.1", "204")] {
        let (next, response) = answer(&format!(
            "{request_line}\nHost: a\nX-Real-IP: 198.51.100.1\nAccept: application/nostr+json\n\n"
        ));
        assert_eq!(next, Next::Close);
        assert!(response.starts_with(&format!("HTTP/1.1 {status} ")));
        for name in ["Origin", "Headers", "Methods"] {
            assert!(response.contains(&format!("\r\nAccess-Control-Allow-{name}: ")));
        }
        assert!(response.contains("\r\nConnection: close\r\n"));
    }
}

#[test]
fn requests_without_one_client_address_are_refused() {
    for address in [
        "",
        "X-Real-IP: \n",
        "X-Real-IP: unknown\n",
        "X-Real-IP: 198.51.100.1, 198.51.100.2\n",
        "X-Real-IP: 198.51.100.1\nX-Real-IP: 198.51.100.1\n",
    ] {
        let (next, response) = answer(&format!("GET / HTTP/1.1\nHost: a\n{address}\n"));
        assert_eq!(next, Next::Close, "{address}");
        assert!(response.starts_with("HTTP/1.1 400 "), "{address}");
    }
}

#[derive(Default)]
struct StallCheck {
    seen_last_time: Option<u32>,
}

impl StallCheck {
    fn is_stalled(&mut self, decoder: &Decoder) -> bool {
        let seen = decoder.unfinished_message();
        let stalled = seen.is_some() && seen == self.seen_last_time;
        self.seen_last_time = seen;
        stalled
    }
}

#[test]
fn dripping_connections_are_found_and_busy_ones_are_not() {
    let fragment = |opcode, fin| {
        let mut out = Vec::new();
        FrameHeader {
            fin,
            mask: Some([1, 2, 3, 4]),
            ..FrameHeader::new(opcode)
        }
        .write_frame(&mut out, b"");
        out
    };
    let start = fragment(OpCode::Text, false);
    let drip = [
        fragment(OpCode::Continuation, false),
        fragment(OpCode::Pong, true),
    ]
    .concat();
    let finish_and_start = [fragment(OpCode::Continuation, true), start.clone()].concat();

    for (between_checks, stalled) in [(drip, true), (finish_and_start, false)] {
        let mut decoder = Decoder::default();
        let mut check = StallCheck::default();
        let mut out = Vec::new();
        assert!(!check.is_stalled(&decoder));
        assert!(echo_until_closed(
            &mut decoder,
            &mut start.clone(),
            &mut out
        ));
        assert!(!check.is_stalled(&decoder));
        assert!(echo_until_closed(
            &mut decoder,
            &mut between_checks.clone(),
            &mut out
        ));
        assert_eq!(check.is_stalled(&decoder), stalled);
    }
}
