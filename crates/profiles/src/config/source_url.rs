use std::fmt::{self, Display, Formatter};

use rustls::pki_types::ServerName;
use serde::Deserialize;
use tungstenite::http::Uri;

const SCHEME: &str = "wss";
const DEFAULT_PORT: u16 = 443;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(try_from = "String")]
pub struct SourceUrl {
    uri: Uri,
    host: String,
    port: u16,
    server_name: ServerName<'static>,
}

impl SourceUrl {
    pub fn uri(&self) -> &Uri {
        &self.uri
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn server_name(&self) -> &ServerName<'static> {
        &self.server_name
    }

    pub(super) fn leads_to_same(&self, other: &Self) -> bool {
        self.host == other.host
            && self.port == other.port
            && self.uri.path_and_query() == other.uri.path_and_query()
    }
}

impl Display for SourceUrl {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        self.uri.fmt(f)
    }
}

impl TryFrom<String> for SourceUrl {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        parse(&text).ok_or_else(|| {
            format!("source url must be {SCHEME}://<host>[:<port>][/<path>]: {text:?}")
        })
    }
}

fn parse(text: &str) -> Option<SourceUrl> {
    if text.contains('#') {
        return None;
    }
    let uri: Uri = text.parse().ok()?;
    let authority = uri.authority()?.as_str();
    let bracketed_host = uri.host()?;
    let port = match authority.strip_prefix(bracketed_host)? {
        "" => DEFAULT_PORT,
        rest => rest
            .strip_prefix(':')
            .filter(|digits| digits.bytes().all(|b| b.is_ascii_digit()))?
            .parse()
            .ok()
            .filter(|port| *port != 0)?,
    };
    let host = bracketed_host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(bracketed_host)
        .to_ascii_lowercase();
    let server_name = ServerName::try_from(host.clone()).ok()?;
    (uri.scheme_str() == Some(SCHEME)).then_some(SourceUrl {
        uri,
        host,
        port,
        server_name,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 接続先のホストとポートを取り出す() {
        for (text, host, port) in [
            ("wss://relay.example", "relay.example", 443),
            ("wss://Relay.Example/", "relay.example", 443),
            ("wss://relay.example:8443/path?a=b", "relay.example", 8443),
            ("wss://127.0.0.1:1/", "127.0.0.1", 1),
            ("wss://[::1]:7777/", "::1", 7777),
            ("wss://[::1]", "::1", 443),
        ] {
            let url = parse(text).unwrap_or_else(|| panic!("{text}"));
            assert_eq!((url.host(), url.port()), (host, port), "{text}");
        }
    }

    #[test]
    fn 暗号化しない接続と_形式の違う_url_は拒否する() {
        for text in [
            "",
            "relay.example",
            "/",
            "ws://relay.example/",
            "http://relay.example/",
            "https://relay.example/",
            "wss://",
            "wss:///path",
            "wss://user@relay.example/",
            "wss://user:password@relay.example/",
            "wss://relay.example:/",
            "wss://relay.example:0/",
            "wss://relay.example:99999/",
            "wss://relay.example:+1/",
            "wss://relay.example/#fragment",
            "wss://relay example/",
            "wss://例え.example/",
            "wss://[::1/",
        ] {
            assert_eq!(parse(text), None, "{text:?}");
        }
    }
}
