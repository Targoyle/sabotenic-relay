use std::net::{IpAddr, SocketAddr};

use sabotenic_ws::Request;

const LIST_HEADER: &str = "x-forwarded-for";

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ClientAddressError {
    #[error("前段からの要求に、接続元のヘッダーが無い")]
    Missing,
    #[error("前段からの要求の、接続元のヘッダーが 1 つに決まらない")]
    Ambiguous,
    #[error("前段からの要求の、接続元のヘッダーの値がアドレスとして読めない")]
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

    pub fn trusted_header(&self, peer: IpAddr) -> Option<&str> {
        self.header
            .as_deref()
            .filter(|_| self.trusted_proxies.contains(&peer.to_canonical()))
    }

    pub fn resolve(
        &self,
        peer: IpAddr,
        request: &Request<'_>,
    ) -> Result<IpAddr, ClientAddressError> {
        match self.trusted_header(peer) {
            Some(header) => parse_address(address_written_by_proxy(request, header)?)
                .ok_or(ClientAddressError::Unreadable),
            None => Ok(peer.to_canonical()),
        }
    }
}

fn address_written_by_proxy<'b>(
    request: &Request<'b>,
    header: &str,
) -> Result<&'b [u8], ClientAddressError> {
    let mut lines = request.header_values(header);
    let first = lines.next().ok_or(ClientAddressError::Missing)?;
    let line = match lines.last() {
        None => first,
        Some(last) if header == LIST_HEADER => last,
        Some(_) => return Err(ClientAddressError::Ambiguous),
    };
    Ok(line
        .rsplit(|&byte| byte == b',')
        .next()
        .unwrap_or(line)
        .trim_ascii())
}

fn parse_address(value: &[u8]) -> Option<IpAddr> {
    let text = std::str::from_utf8(value).ok()?;
    let address = text
        .parse::<IpAddr>()
        .ok()
        .or_else(|| Some(text.parse::<SocketAddr>().ok()?.ip()))?;
    Some(address.to_canonical())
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
        let mut head = "GET / HTTP/1.1\r\nHost: relay.example\r\n".to_owned();
        for (name, value) in lines {
            head += &format!("{name}: {value}\r\n");
        }
        head += "\r\n";
        let request = parse_request(head.as_bytes(), 8192).unwrap().unwrap();
        policy
            .resolve(peer.parse().unwrap(), &request)
            .map(|address| address.to_string())
    }

    #[test]
    fn 信用する前段のヘッダーだけを読む() {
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
    fn ヘッダーが無ければ断る() {
        assert_eq!(
            resolve("x-real-ip", PROXY, &[]),
            Err(ClientAddressError::Missing)
        );
    }

    #[test]
    fn 重なったヘッダーは断る() {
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
    fn アドレスとして読めない値は断る() {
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
