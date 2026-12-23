use std::fmt::{self, Display, Formatter};
use std::net::Ipv6Addr;

use serde::{Deserialize, Deserializer};

const MAX_URL_BYTES: usize = 1024;
const MAX_HOST_BYTES: usize = 253;
const MAX_PORT_DIGITS: usize = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicUrl {
    text: String,
    target: Target,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Target {
    is_encrypted: bool,
    host: Host,
    port: u16,
    path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Host {
    Name(String),
    Ipv6(Ipv6Addr),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Scheme {
    is_encrypted: bool,
    is_websocket: bool,
}

impl PublicUrl {
    pub fn matches(&self, url: &str) -> bool {
        Target::parse(url).is_some_and(|(_, target)| target == self.target)
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    pub fn spellings(&self) -> [String; 4] {
        let (_, rest) = self.text.split_once("://").unwrap_or_default();
        let rest = rest.strip_suffix('/').unwrap_or(rest);
        let (websocket, http) = match self.target.is_encrypted {
            true => ("wss", "https"),
            false => ("ws", "http"),
        };
        [
            format!("{websocket}://{rest}"),
            format!("{websocket}://{rest}/"),
            format!("{http}://{rest}"),
            format!("{http}://{rest}/"),
        ]
    }
}

impl Display for PublicUrl {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

impl TryFrom<String> for PublicUrl {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        match Target::parse(&text) {
            Some((scheme, target)) if scheme.is_websocket => Ok(Self { text, target }),
            _ => Err(format!(
                "public URL must be wss://<host>[:<port>][/<path>] (ws:// is for development) in ASCII without user information, query and fragment, at most {MAX_URL_BYTES} bytes: {text:?}"
            )),
        }
    }
}

pub(super) fn optional_public_url<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<PublicUrl>, D::Error> {
    let text = String::deserialize(deserializer)?;
    (!text.is_empty())
        .then(|| PublicUrl::try_from(text))
        .transpose()
        .map_err(serde::de::Error::custom)
}

impl Target {
    fn parse(url: &str) -> Option<(Scheme, Self)> {
        let is_plain = |b: u8| b.is_ascii_graphic() && !matches!(b, b'?' | b'#' | b'\\');
        if url.len() > MAX_URL_BYTES || !url.bytes().all(is_plain) {
            return None;
        }
        let (scheme, rest) = url.split_once("://")?;
        let scheme = Scheme::parse(scheme)?;
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        let (host, port) = parse_authority(authority)?;
        let target = Self {
            is_encrypted: scheme.is_encrypted,
            host,
            port: port.unwrap_or(scheme.default_port()),
            path: path.strip_suffix('/').unwrap_or(path).to_owned(),
        };
        Some((scheme, target))
    }
}

impl Scheme {
    fn parse(name: &str) -> Option<Self> {
        [
            ("wss", true, true),
            ("https", true, false),
            ("ws", false, true),
            ("http", false, false),
        ]
        .into_iter()
        .find(|(known, _, _)| known.eq_ignore_ascii_case(name))
        .map(|(_, is_encrypted, is_websocket)| Self {
            is_encrypted,
            is_websocket,
        })
    }

    fn default_port(self) -> u16 {
        if self.is_encrypted { 443 } else { 80 }
    }
}

pub(super) fn parse_authority(authority: &str) -> Option<(Host, Option<u16>)> {
    if let Some(rest) = authority.strip_prefix('[') {
        let (address, after) = rest.split_once(']')?;
        let port = match after {
            "" => None,
            _ => Some(parse_port(after.strip_prefix(':')?)?),
        };
        return Some((Host::Ipv6(address.parse().ok()?), port));
    }
    let (name, port) = match authority.split_once(':') {
        Some((name, port)) => (name, Some(parse_port(port)?)),
        None => (authority, None),
    };
    is_host_name(name).then(|| (Host::Name(name.to_ascii_lowercase()), port))
}

fn is_host_name(name: &str) -> bool {
    let is_allowed = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_');
    name.len() <= MAX_HOST_BYTES
        && name
            .split('.')
            .all(|label| !label.is_empty() && label.bytes().all(is_allowed))
}

fn parse_port(digits: &str) -> Option<u16> {
    let is_number = digits.len() <= MAX_PORT_DIGITS && digits.bytes().all(|b| b.is_ascii_digit());
    is_number
        .then(|| digits.parse().ok())
        .flatten()
        .filter(|port| *port != 0)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn public_url(text: &str) -> PublicUrl {
        PublicUrl::try_from(text.to_owned()).unwrap()
    }

    #[test]
    fn 公開_url_は_websocket_のスキームとホストを求める() {
        for text in [
            "wss://relay.example/",
            "wss://relay.example",
            "WSS://Relay.Example:8443/nostr",
            "ws://127.0.0.1:7777/",
            "ws://localhost",
            "wss://[2001:db8::1]:443/",
        ] {
            assert_eq!(public_url(text).as_str(), text);
            assert_eq!(public_url(text).to_string(), text);
            assert!(public_url(text).matches(text), "{text}");
        }
        let too_long = format!("wss://relay.example/{}", "x".repeat(MAX_URL_BYTES));
        for text in [
            "",
            "relay.example",
            "//relay.example/",
            "https://relay.example/",
            "http://relay.example/",
            "wss:/relay.example/",
            "wss://",
            "wss:///nostr",
            "wss://:443/",
            "wss://relay.example:/",
            "wss://relay.example:0/",
            "wss://relay.example:65536/",
            "wss://relay.example:+443/",
            "wss://relay.example:443:443/",
            "wss://relay..example/",
            "wss://relay.example./",
            "wss://user@relay.example/",
            "wss://user:password@relay.example/",
            "wss://relay.example/?a=1",
            "wss://relay.example/#a",
            "wss://relay.example/a b",
            " wss://relay.example/",
            "wss://relay.example/\n",
            "wss://リレー.example/",
            "wss://relay.example\\@other.example/",
            "wss://[2001:db8::1/",
            "wss://[relay.example]/",
            "wss://[2001:db8::1]443/",
            "wss://2001:db8::1/",
            &too_long,
        ] {
            let error = PublicUrl::try_from(text.to_owned()).unwrap_err();
            assert!(error.starts_with("public URL must be "), "{error}");
        }
    }

    #[test]
    fn 完全一致で比較する表記は_2_つのスキームと末尾のスラッシュの有無だけになる() {
        for text in ["wss://relay.example", "wss://relay.example/"] {
            assert_eq!(
                public_url(text).spellings(),
                [
                    "wss://relay.example",
                    "wss://relay.example/",
                    "https://relay.example",
                    "https://relay.example/",
                ]
            );
        }
        assert_eq!(
            public_url("WS://Localhost:7777/nostr").spellings(),
            [
                "ws://Localhost:7777/nostr",
                "ws://Localhost:7777/nostr/",
                "http://Localhost:7777/nostr",
                "http://Localhost:7777/nostr/",
            ]
        );
    }

    #[test]
    fn 書き方だけが違う_url_は同じリレーを指すとみなす() {
        let root = public_url("wss://relay.example/");
        for url in [
            "wss://relay.example",
            "WSS://RELAY.example/",
            "wss://relay.example:443/",
            "https://relay.example",
            "HTTPS://relay.example:443",
        ] {
            assert!(root.matches(url), "{url}");
        }
        let with_path = public_url("ws://relay.example:80/nostr");
        for url in [
            "ws://relay.example/nostr/",
            "http://Relay.Example/nostr",
            "http://relay.example:080/nostr",
        ] {
            assert!(with_path.matches(url), "{url}");
        }
        assert!(public_url("wss://[2001:db8::1]/").matches("https://[2001:DB8:0::1]:443"));
    }

    #[test]
    fn 別の場所を指す_url_や余分な要素のある_url_は一致させない() {
        let url = public_url("wss://relay.example/nostr");
        for other in [
            "",
            "relay.example/nostr",
            "ws://relay.example/nostr",
            "ws://relay.example:443/nostr",
            "ftp://relay.example/nostr",
            "wss://relay.example/",
            "wss://relay.example/Nostr",
            "wss://relay.example/nostr//",
            "wss://relay.example//nostr",
            "wss://relay.example/nostr/other",
            "wss://relay.example/nostr?",
            "wss://relay.example/nostr?a=1",
            "wss://relay.example/nostr#",
            "wss://relay.example:8443/nostr",
            "wss://other.example/nostr",
            "wss://relay.example.other.example/nostr",
            "wss://sub.relay.example/nostr",
            "wss://user@relay.example/nostr",
            "wss://relay.example@other.example/nostr",
            "wss://other.example\\@relay.example/nostr",
        ] {
            assert!(!url.matches(other), "{other}");
        }
    }

    proptest! {
        #[test]
        fn どのような文字列でも_panic_しない(text in ".{0,200}") {
            let _ = PublicUrl::try_from(text.clone());
            let _ = public_url("wss://relay.example/").matches(&text);
        }

        #[test]
        fn url_に似た文字列でも_panic_せず_受理した値は自身と一致する(
            text in "(wss?|https?)://[a-z\\[\\]:.@0-9é]{0,20}(:[0-9+]{0,6})?[/a-z?#é]{0,8}"
        ) {
            if let Ok(url) = PublicUrl::try_from(text.clone()) {
                prop_assert!(url.matches(&text));
                for spelling in url.spellings() {
                    prop_assert!(url.matches(&spelling), "{}", spelling);
                }
                let with_query = format!("{text}?");
                prop_assert!(!url.matches(&with_query));
            }
        }

        #[test]
        fn 大文字と小文字_既定ポート_末尾のスラッシュ_スキームの対応を区別しない(
            host in "[a-z0-9]{1,10}(\\.[a-z0-9]{1,10}){0,3}",
            path in "(/[a-zA-Z0-9]{1,8}){0,3}",
            is_encrypted: bool,
            is_uppercase: bool,
            is_http: bool,
            has_port: bool,
            has_slash: bool,
        ) {
            let (websocket, http, port) = match is_encrypted {
                true => ("wss", "https", ":443"),
                false => ("ws", "http", ":80"),
            };
            let url = public_url(&format!("{websocket}://{host}{path}"));
            let scheme = if is_http { http } else { websocket };
            let port = if has_port { port } else { "" };
            let mut origin = format!("{scheme}://{host}{port}");
            if is_uppercase {
                origin.make_ascii_uppercase();
            }
            let slash = if has_slash { "/" } else { "" };
            let written = format!("{origin}{path}{slash}");
            prop_assert!(url.matches(&written), "{}", written);
        }
    }
}
