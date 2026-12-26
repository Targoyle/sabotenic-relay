use std::fmt::{self, Display, Formatter};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::ConfigError;

const UNIX_PREFIX: &str = "unix:";
const WEBSOCKET_PREFIX: &str = "ws://";
const OWNER_CAN_USE: u32 = 0o600;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct SocketPath(PathBuf);

impl SocketPath {
    pub fn as_path(&self) -> &Path {
        &self.0
    }

    #[cfg(unix)]
    pub(super) fn validate(&self, name: &str) -> Result<(), ConfigError> {
        match std::os::unix::net::SocketAddr::from_pathname(&self.0) {
            Ok(_) => Ok(()),
            Err(error) => super::invalid(format!(
                "path in {name} cannot be used for a Unix domain socket: {error}"
            )),
        }
    }

    #[cfg(not(unix))]
    pub(super) fn validate(&self, _name: &str) -> Result<(), ConfigError> {
        Ok(())
    }
}

impl From<PathBuf> for SocketPath {
    fn from(path: PathBuf) -> Self {
        Self(path)
    }
}

impl TryFrom<String> for SocketPath {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        match text.strip_prefix(UNIX_PREFIX) {
            Some(path) if !path.is_empty() => Ok(Self(PathBuf::from(path))),
            _ => Err(format!("socket must be {UNIX_PREFIX}<path>: {text:?}")),
        }
    }
}

impl Display for SocketPath {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{UNIX_PREFIX}{}", self.0.display())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub enum RelayAddress {
    Unix(SocketPath),
    Loopback(SocketAddr),
}

impl TryFrom<String> for RelayAddress {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        let Some(authority) = text.strip_prefix(WEBSOCKET_PREFIX) else {
            return SocketPath::try_from(text).map(Self::Unix).map_err(|error| {
                format!("relay address must be {UNIX_PREFIX}<path> or {WEBSOCKET_PREFIX}<loopback address>:<port>; {error}")
            });
        };
        let authority = authority.strip_suffix('/').unwrap_or(authority);
        authority
            .parse::<SocketAddr>()
            .ok()
            .filter(|address| address.ip().to_canonical().is_loopback() && address.port() != 0)
            .map(Self::Loopback)
            .ok_or_else(|| {
                format!(
                    "relay address must be a loopback IP address with a port, such as {WEBSOCKET_PREFIX}127.0.0.1:7777: {text:?}"
                )
            })
    }
}

impl Display for RelayAddress {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unix(path) => path.fmt(f),
            Self::Loopback(address) => write!(f, "{WEBSOCKET_PREFIX}{address}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct SocketMode(u32);

impl SocketMode {
    pub const OWNER_AND_GROUP: Self = Self(0o660);

    pub fn bits(self) -> u32 {
        let Self(bits) = self;
        bits
    }
}

impl TryFrom<String> for SocketMode {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        let is_three_octal_digits =
            text.len() == 3 && text.bytes().all(|b| matches!(b, b'0'..=b'7'));
        u32::from_str_radix(&text, 8)
            .ok()
            .filter(|bits| is_three_octal_digits && bits & OWNER_CAN_USE == OWNER_CAN_USE)
            .map(Self)
            .ok_or_else(|| {
                format!(
                    "socket mode must be three octal digits and let the owner read and write (6 in the first digit): {text:?}"
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn relay(text: &str) -> Result<RelayAddress, String> {
        RelayAddress::try_from(text.to_owned())
    }

    #[test]
    fn リレーのアドレスは_ソケットのパスか_ループバックのポートだけを受け付ける() {
        for (text, shown) in [
            ("unix:/run/relay.sock", "unix:/run/relay.sock"),
            ("unix:relay.sock", "unix:relay.sock"),
            ("ws://127.0.0.1:7777", "ws://127.0.0.1:7777"),
            ("ws://127.0.0.1:7777/", "ws://127.0.0.1:7777"),
            ("ws://[::1]:7777", "ws://[::1]:7777"),
        ] {
            assert_eq!(relay(text).unwrap().to_string(), shown);
        }
        for text in [
            "",
            "unix:",
            "/run/relay.sock",
            "127.0.0.1:7777",
            "ws://127.0.0.1",
            "ws://127.0.0.1:0",
            "ws://127.0.0.1:7777/path",
            "ws://192.0.2.1:7777",
            "ws://0.0.0.0:7777",
            "ws://localhost:7777",
            "ws://relay.example:7777",
            "wss://127.0.0.1:7777",
        ] {
            assert!(relay(text).is_err(), "{text:?}");
        }
    }

    #[test]
    fn アクセス権は_所有者が読み書きできる_3_桁の_8_進数だけを受け付ける() {
        let mode = |text: &str| SocketMode::try_from(text.to_owned()).map(SocketMode::bits);
        assert_eq!(mode("660"), Ok(0o660));
        assert_eq!(mode("777"), Ok(0o777));
        for text in ["", "66", "0660", "668", "460", "060", "+60", " 660"] {
            assert!(mode(text).is_err(), "{text:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn 長すぎるパスはソケットに使えない() {
        let path = SocketPath::from(PathBuf::from(format!("/{}", "a".repeat(200))));
        assert!(path.validate("wanted.socket").is_err());
        assert!(SocketPath::from(PathBuf::from("/a")).validate("x").is_ok());
    }
}
