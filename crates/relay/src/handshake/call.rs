use sabotenic_ws::{ResponseError, write_response};

use super::response::{CLOSE, WITH_POST, with_cors_for};
use crate::management::{CallRefusal, JSON_RPC, error_json};

pub const CONTINUE: &[u8] = b"HTTP/1.1 100 Continue\r\n\r\n";
const NOT_STORED: (&str, &str) = ("Cache-Control", "no-store");
const CHALLENGE: (&str, &str) = ("WWW-Authenticate", "Nostr");

pub(super) fn write_refusal(out: &mut Vec<u8>, refusal: CallRefusal) -> Result<(), ResponseError> {
    write_call_response(out, refusal.status(), &error_json(&refusal.to_string()))
}

pub fn write_call_response(
    out: &mut Vec<u8>,
    status: u16,
    json: &[u8],
) -> Result<(), ResponseError> {
    let mut headers = with_cors_for(WITH_POST, &[("Content-Type", JSON_RPC), NOT_STORED]);
    if status == 401 {
        headers.push(CHALLENGE);
    }
    headers.push(CLOSE);
    write_response(out, status, &headers, json)
}
