use std::ops::Range;

use sabotenic_ws::{ResponseError, write_response};

const STATUS_IN_RESPONSE: Range<usize> = 9..12;
pub(super) const NOSTR_JSON: &str = "application/nostr+json";
pub(super) const CLOSE: (&str, &str) = ("Connection", "close");
pub(super) const VARY: (&str, &str) = ("Vary", "Accept, Upgrade");
pub(super) const CORS: [(&str, &str); 3] = [
    ("Access-Control-Allow-Origin", "*"),
    ("Access-Control-Allow-Headers", "*"),
    ("Access-Control-Allow-Methods", "GET, HEAD, OPTIONS"),
];

macro_rules! refusal_before_reading {
    ($status:literal) => {
        concat!(
            "HTTP/1.1 ",
            $status,
            "\r\nAccess-Control-Allow-Origin: *",
            "\r\nAccess-Control-Allow-Headers: *",
            "\r\nAccess-Control-Allow-Methods: GET, HEAD, OPTIONS",
            "\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
        )
        .as_bytes()
    };
}

pub const REFUSAL_WHEN_FULL: &[u8] = refusal_before_reading!("503 Service Unavailable");
pub const REFUSAL_FOR_SOURCE: &[u8] = refusal_before_reading!("429 Too Many Requests");

pub fn status_of(response: &[u8]) -> Option<u16> {
    let digits = response.get(STATUS_IN_RESPONSE)?;
    std::str::from_utf8(digits).ok()?.parse().ok()
}

pub(super) fn answer_without_body(method: &str, out: &mut Vec<u8>) -> Result<(), ResponseError> {
    match method {
        "OPTIONS" => write_response(out, 204, &with_cors(&[CLOSE]), b""),
        _ => write_refusal(out, 405, &[("Allow", "GET, HEAD, OPTIONS"), CLOSE]),
    }
}

pub(super) fn with_cors<'a>(headers: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
    CORS.iter().chain(headers).copied().collect()
}

pub(super) fn write_refusal(
    out: &mut Vec<u8>,
    status: u16,
    headers: &[(&str, &str)],
) -> Result<(), ResponseError> {
    write_response(out, status, &with_cors(headers), b"")
}
