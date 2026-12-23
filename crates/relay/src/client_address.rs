use std::fmt::{self, Display, Formatter};
use std::net::{IpAddr, SocketAddr};

use sabotenic_ws::{Request, SingleHeader};

const LIST_HEADER: &str = "x-forwarded-for";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Address(IpAddr),
    #[cfg(unix)]
    UnixSocket,
}

impl Source {
    pub fn address(self) -> Option<IpAddr> {
        match self {
            Self::Address(address) => Some(address),
            #[cfg(unix)]
            Self::UnixSocket => None,
        }
    }
}

impl From<IpAddr> for Source {
    fn from(address: IpAddr) -> Self {
        Self::Address(address.to_canonical())
    }
}

impl Display for Source {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Address(address) => address.fmt(f),
            #[cfg(unix)]
            Self::UnixSocket => f.write_str("unix"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ClientAddressError {
    #[error("no source header in the request from the proxy")]
    Missing,
    #[error("more than one source header in the request from the proxy")]
    Ambiguous,
    #[error("source header in the request from the proxy is not a valid address")]
    Unreadable,
}

#[derive(Debug, Clone)]
pub struct ClientAddressPolicy {
    header: Option<String>,
    trusted_proxies: Vec<IpAddr>,
}

impl ClientAddressPolicy {
    pub fn new(header: &str, trusted_proxies: &[IpAddr]) -> Self {
        Self {
            header: (!header.is_empty()).then(|| header.to_ascii_lowercase()),
            trusted_proxies: trusted_proxies.iter().map(IpAddr::to_canonical).collect(),
        }
    }

    pub fn trusts(&self, peer: Source) -> bool {
        match peer {
            Source::Address(address) => self.trusted_proxies.contains(&address),
            #[cfg(unix)]
            Source::UnixSocket => true,
        }
    }

    pub fn trusted_header(&self, peer: Source) -> Option<&str> {
        self.header.as_deref().filter(|_| self.trusts(peer))
    }

    pub fn resolve(
        &self,
        peer: Source,
        request: &Request<'_>,
    ) -> Result<Source, ClientAddressError> {
        match self.trusted_header(peer) {
            Some(header) => parse_address(address_written_by_proxy(request, header)?)
                .map(Source::from)
                .ok_or(ClientAddressError::Unreadable),
            None => Ok(peer),
        }
    }
}

fn address_written_by_proxy<'b>(
    request: &Request<'b>,
    header: &str,
) -> Result<&'b [u8], ClientAddressError> {
    let value = match header {
        LIST_HEADER => request.last_x_forwarded_for(),
        _ => request.unique_header(header),
    };
    match value {
        SingleHeader::One(value) => Ok(value),
        SingleHeader::Missing => Err(ClientAddressError::Missing),
        SingleHeader::Duplicate => Err(ClientAddressError::Ambiguous),
    }
}

fn parse_address(value: &[u8]) -> Option<IpAddr> {
    let text = std::str::from_utf8(value).ok()?;
    let address = text
        .parse::<IpAddr>()
        .ok()
        .or_else(|| Some(text.parse::<SocketAddr>().ok()?.ip()))?;
    Some(address)
}

#[cfg(test)]
mod tests {
    use sabotenic_ws::parse_request;

    use super::*;

    const PROXY: &str = "127.0.0.1";

    fn resolve(
        header: &str,
        peer: &str,
        lines: &[(&str, &str)],
    ) -> Result<String, ClientAddressError> {
        let policy = ClientAddressPolicy::new(header, &[PROXY.parse().unwrap()]);
        let peer = peer.parse::<IpAddr>().unwrap();
        resolve_by(&policy, peer.into(), lines)
    }

    fn resolve_by(
        policy: &ClientAddressPolicy,
        peer: Source,
        lines: &[(&str, &str)],
    ) -> Result<String, ClientAddressError> {
        let mut head = "GET / HTTP/1.1\r\nHost: relay.example\r\n".to_owned();
        for (name, value) in lines {
            head += &format!("{name}: {value}\r\n");
        }
        head += "\r\n";
        let request = parse_request(head.as_bytes(), 8192).unwrap().unwrap();
        policy
            .resolve(peer, &request)
            .map(|source| source.to_string())
    }

    #[cfg(unix)]
    #[test]
    fn unix_ドメインソケットの相手は_アドレスを照合せずに信用する() {
        let resolve = |header: &str, lines: &[(&str, &str)]| {
            resolve_by(
                &ClientAddressPolicy::new(header, &[]),
                Source::UnixSocket,
                lines,
            )
        };
        let one = ("X-Real-IP", "192.0.2.7");
        assert_eq!(resolve("x-real-ip", &[one]).unwrap(), "192.0.2.7");
        assert_eq!(resolve("", &[one]).unwrap(), "unix");
        assert!(ClientAddressPolicy::new("", &[]).trusts(Source::UnixSocket));
        assert_eq!(Source::UnixSocket.address(), None);
        for (lines, error) in [
            (vec![], ClientAddressError::Missing),
            (vec![one, one], ClientAddressError::Ambiguous),
            (vec![("X-Real-IP", "unix")], ClientAddressError::Unreadable),
        ] {
            assert_eq!(resolve("x-real-ip", &lines), Err(error));
        }
    }

    #[test]
    fn 信頼するリバースプロキシのヘッダーのみを読む() {
        let lines = [("X-Real-IP", "192.0.2.7")];
        assert_eq!(resolve("x-real-ip", PROXY, &lines).unwrap(), "192.0.2.7");
        assert_eq!(
            resolve("x-real-ip", "::ffff:127.0.0.1", &lines).unwrap(),
            "192.0.2.7"
        );
        assert_eq!(
            resolve("x-real-ip", "198.51.100.1", &lines).unwrap(),
            "198.51.100.1"
        );
        assert_eq!(resolve("", PROXY, &lines).unwrap(), PROXY);
    }

    #[test]
    fn ヘッダーが無ければ拒否する() {
        assert_eq!(
            resolve("x-real-ip", PROXY, &[]),
            Err(ClientAddressError::Missing)
        );
    }

    #[test]
    fn 重複したヘッダーは拒否する() {
        let lines = [("X-Real-IP", "192.0.2.7"), ("x-real-ip", "192.0.2.8")];
        assert_eq!(
            resolve("x-real-ip", PROXY, &lines),
            Err(ClientAddressError::Ambiguous)
        );
    }

    #[test]
    fn x_forwarded_for_は最後の行のいちばん右を使う() {
        let one_line = [("X-Forwarded-For", "203.0.113.9, 192.0.2.7")];
        assert_eq!(
            resolve("x-forwarded-for", PROXY, &one_line).unwrap(),
            "192.0.2.7"
        );
        let appended_line = [
            ("X-Forwarded-For", "203.0.113.9"),
            ("X-Forwarded-For", "192.0.2.7"),
        ];
        assert_eq!(
            resolve("x-forwarded-for", PROXY, &appended_line).unwrap(),
            "192.0.2.7"
        );
    }

    #[test]
    fn アドレスとして不正な値は拒否する() {
        for value in ["", "unknown", "192.0.2.7,", "192.0.2.256", "relay.example"] {
            assert_eq!(
                resolve("x-real-ip", PROXY, &[("X-Real-IP", value)]),
                Err(ClientAddressError::Unreadable),
                "{value:?}"
            );
        }
    }

    #[test]
    fn ポートの付いた値も読む() {
        for (value, address) in [
            ("192.0.2.7:1234", "192.0.2.7"),
            ("[2001:db8::1]:1234", "2001:db8::1"),
            ("2001:db8::1", "2001:db8::1"),
        ] {
            assert_eq!(
                resolve("x-real-ip", PROXY, &[("X-Real-IP", value)]).unwrap(),
                address
            );
        }
    }
}
