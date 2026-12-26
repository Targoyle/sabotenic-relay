use std::collections::BTreeMap;

use serde::Deserialize;
use tungstenite::http::header::{
    CONNECTION, CONTENT_LENGTH, HeaderMap, HeaderName, HeaderValue, TRANSFER_ENCODING, UPGRADE,
};

const MAX_HEADERS: usize = 16;
const MAX_VALUE_BYTES: usize = 1024;
const WEBSOCKET_HEADERS: &str = "sec-websocket-";

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(try_from = "BTreeMap<String, String>")]
pub struct RelayHeaders(HeaderMap);

impl RelayHeaders {
    pub fn add_to(&self, headers: &mut HeaderMap) {
        for (name, value) in &self.0 {
            headers.insert(name, value.clone());
        }
    }
}

impl TryFrom<BTreeMap<String, String>> for RelayHeaders {
    type Error = String;

    fn try_from(table: BTreeMap<String, String>) -> Result<Self, String> {
        if table.len() > MAX_HEADERS {
            return Err(format!("at most {MAX_HEADERS} relay headers are allowed"));
        }
        let mut headers = HeaderMap::new();
        for (name, value) in table {
            let parsed = HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| format!("invalid header name: {name:?}"))?;
            if belongs_to_the_connection(&parsed) {
                return Err(format!("the header {parsed} cannot be configured"));
            }
            let value = HeaderValue::from_str(&value)
                .ok()
                .filter(|value| value.len() <= MAX_VALUE_BYTES)
                .ok_or_else(|| {
                    format!("the header {parsed} must have at most {MAX_VALUE_BYTES} printable ASCII characters")
                })?;
            if headers.insert(&parsed, value).is_some() {
                return Err(format!("the header {parsed} is listed twice"));
            }
        }
        Ok(Self(headers))
    }
}

fn belongs_to_the_connection(name: &HeaderName) -> bool {
    [CONNECTION, CONTENT_LENGTH, TRANSFER_ENCODING, UPGRADE].contains(name)
        || name.as_str().starts_with(WEBSOCKET_HEADERS)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(pairs: &[(&str, &str)]) -> Result<RelayHeaders, String> {
        let pairs = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()));
        RelayHeaders::try_from(pairs.collect::<BTreeMap<_, _>>())
    }

    #[test]
    fn 指定したヘッダーを加え_同じ名前のものは置き換える() {
        let mut headers = HeaderMap::new();
        headers.insert("host", HeaderValue::from_static("localhost"));
        let configured = read(&[("Host", "relay.example"), ("x-real-ip", "127.0.0.1")]).unwrap();
        configured.add_to(&mut headers);
        assert_eq!(headers.len(), 2);
        assert_eq!(headers["host"], "relay.example");
        assert_eq!(headers["x-real-ip"], "127.0.0.1");
    }

    #[test]
    fn 接続に必要なヘッダーと_行を分ける値と_重複は拒否する() {
        for pairs in [
            &[("connection", "close")][..],
            &[("Upgrade", "h2c")],
            &[("content-length", "1")],
            &[("transfer-encoding", "chunked")],
            &[("Sec-WebSocket-Key", "x")],
            &[("", "x")],
            &[("a b", "x")],
            &[("x-a", "1\r\nx-b: 2")],
            &[("x-a", "あ")],
            &[("x-a", &"1".repeat(1025))],
            &[("X-Real-IP", "127.0.0.1"), ("x-real-ip", "127.0.0.2")],
        ] {
            assert!(read(pairs).is_err(), "{pairs:?}");
        }
        let names: Vec<String> = (0..17).map(|n| format!("x-{n}")).collect();
        let many: Vec<_> = names.iter().map(|name| (name.as_str(), "1")).collect();
        assert!(read(&many).is_err());
        assert!(read(&many[..16]).is_ok());
    }
}
