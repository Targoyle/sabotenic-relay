use std::net::IpAddr;

use sabotenic_ws::{
    Request, RequestError, ResponseError, parse_request, write_response, write_response_head,
};

use crate::client_address::ClientAddressPolicy;
use crate::config::Config;
use crate::info::relay_information;

const NOSTR_JSON: &str = "application/nostr+json";
const CLOSE: (&str, &str) = ("Connection", "close");
const PLAIN_TEXT: (&str, &str) = ("Content-Type", "text/plain; charset=utf-8");
const CORS: [(&str, &str); 3] = [
    ("Access-Control-Allow-Origin", "*"),
    ("Access-Control-Allow-Headers", "*"),
    ("Access-Control-Allow-Methods", "GET, HEAD, OPTIONS"),
];

pub const REFUSAL_WHEN_FULL: &[u8] =
    b"HTTP/1.1 503 Service Unavailable\r\nConnection: close\r\nContent-Length: 0\r\n\r\n";
pub const REFUSAL_FOR_SOURCE: &[u8] =
    b"HTTP/1.1 429 Too Many Requests\r\nConnection: close\r\nContent-Length: 0\r\n\r\n";

#[derive(Debug)]
pub struct HandshakeRules {
    pub addresses: ClientAddressPolicy,
    max_head_bytes: usize,
    information: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Upgraded { head_len: usize },
    Finished,
}

impl HandshakeRules {
    pub fn new(config: &Config) -> Result<Self, serde_json::Error> {
        Ok(Self {
            addresses: ClientAddressPolicy::new(
                &config.server.client_ip_header,
                &config.server.trusted_proxies,
            ),
            max_head_bytes: config.limits.max_http_head_bytes,
            information: relay_information(config)?,
        })
    }

    pub fn max_head_bytes(&self) -> usize {
        self.max_head_bytes
    }

    pub fn answer(
        &self,
        head: &[u8],
        peer: IpAddr,
        admit: impl FnOnce(IpAddr) -> bool,
        out: &mut Vec<u8>,
    ) -> Option<Answer> {
        let request = match parse_request(head, self.max_head_bytes) {
            Ok(None) => return None,
            Ok(Some(request)) => request,
            Err(error) => {
                refuse_unreadable(error, out);
                return Some(Answer::Finished);
            }
        };
        let written = self.answer_request(&request, peer, admit, out);
        Some(written.unwrap_or(Answer::Finished))
    }

    fn answer_request(
        &self,
        request: &Request<'_>,
        peer: IpAddr,
        admit: impl FnOnce(IpAddr) -> bool,
        out: &mut Vec<u8>,
    ) -> Result<Answer, ResponseError> {
        let finished = |written: Result<(), ResponseError>| written.map(|()| Answer::Finished);
        let source = match self.addresses.resolve(peer, request) {
            Ok(source) => source,
            Err(error) => {
                tracing::debug!(%peer, %error, "接続元が決まらない要求を断った");
                return finished(write_response(out, 400, &[CLOSE], b""));
            }
        };
        if request.path() != "/" {
            return finished(write_response(out, 404, &[CLOSE], b""));
        }
        if !admit(source) {
            tracing::debug!(%source, "接続元ごとの上限を超えた接続を断った");
            return finished(write_response(out, 429, &[CLOSE], b""));
        }
        match request.upgrade() {
            Ok(Some(_)) if announces_body(request) => {
                finished(write_response(out, 400, &[CLOSE], b""))
            }
            Ok(Some(upgrade)) => {
                upgrade.write_response(out, &[])?;
                Ok(Answer::Upgraded {
                    head_len: request.head_len(),
                })
            }
            Ok(None) => finished(self.answer_plain_http(request, out)),
            Err(error) => finished(write_response(out, error.status(), error.headers(), b"")),
        }
    }

    fn answer_plain_http(
        &self,
        request: &Request<'_>,
        out: &mut Vec<u8>,
    ) -> Result<(), ResponseError> {
        let [origin, headers, methods] = CORS;
        let information = &self.information;
        let document_headers = [
            ("Content-Type", NOSTR_JSON),
            origin,
            headers,
            methods,
            CLOSE,
        ];
        match request.method() {
            "GET" if request.accepts(NOSTR_JSON) => {
                write_response(out, 200, &document_headers, information)
            }
            "HEAD" if request.accepts(NOSTR_JSON) => {
                write_response_head(out, 200, &document_headers, information.len())
            }
            "OPTIONS" => write_response(out, 204, &[origin, headers, methods, CLOSE], b""),
            "GET" | "HEAD" => {
                let body = b"This is a Nostr relay. Connect with a WebSocket client.\n";
                let headers = [
                    PLAIN_TEXT,
                    ("Upgrade", "websocket"),
                    ("Connection", "Upgrade, close"),
                ];
                write_response_head(out, 426, &headers, body.len())?;
                if request.method() == "GET" {
                    out.extend_from_slice(body);
                }
                Ok(())
            }
            _ => write_response(out, 405, &[("Allow", "GET, HEAD, OPTIONS"), CLOSE], b""),
        }
    }
}

fn refuse_unreadable(error: RequestError, out: &mut Vec<u8>) {
    if write_response(out, error.status(), error.headers(), b"").is_err() {
        out.clear();
    }
}

fn announces_body(request: &Request<'_>) -> bool {
    request.header("transfer-encoding").is_some()
        || request
            .header_values("content-length")
            .any(|length| length != b"0")
}

#[cfg(test)]
mod tests {
    use super::*;

    const UPGRADE: &str = "Upgrade: websocket\r\nConnection: Upgrade\r\n\
        Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n";

    fn exchange(config: &Config, request: &str) -> (Option<Answer>, String) {
        let rules = HandshakeRules::new(config).unwrap();
        let mut out = Vec::new();
        let peer = IpAddr::from([127, 0, 0, 1]);
        let answer = rules.answer(request.as_bytes(), peer, |_| true, &mut out);
        (answer, String::from_utf8(out).unwrap())
    }

    fn status(request: &str) -> String {
        let (answer, response) = exchange(&Config::default(), request);
        assert!(answer.is_some(), "{request}");
        response.split(' ').nth(1).unwrap_or_default().to_owned()
    }

    #[test]
    fn 直下のパスだけがアップグレードを受ける() {
        let request =
            |target: &str| format!("GET {target} HTTP/1.1\r\nHost: relay.example\r\n{UPGRADE}\r\n");
        let (answer, response) = exchange(&Config::default(), &request("/"));
        assert_eq!(
            answer,
            Some(Answer::Upgraded {
                head_len: request("/").len()
            })
        );
        assert!(response.contains("s3pPLMBiTxaQ9kYGzzhZRbK+xOo="));
        assert_eq!(status(&request("/?token=1")), "101");
        for target in ["/chat", "//", "/index.html?x=/", "*"] {
            assert_eq!(status(&request(target)), "404", "{target}");
        }
    }

    #[test]
    fn 途中までの要求には答えない() {
        let whole = format!("GET / HTTP/1.1\r\nHost: relay.example\r\n{UPGRADE}\r\n");
        let (answer, response) = exchange(&Config::default(), &whole[..whole.len() - 1]);
        assert_eq!(answer, None);
        assert_eq!(response, "");
    }

    #[test]
    fn 本文を持つアップグレードを断る() {
        for header in ["Content-Length: 5", "Transfer-Encoding: chunked"] {
            let request =
                format!("GET / HTTP/1.1\r\nHost: relay.example\r\n{UPGRADE}{header}\r\n\r\n");
            assert_eq!(status(&request), "400", "{header}");
        }
        let request =
            format!("GET / HTTP/1.1\r\nHost: relay.example\r\n{UPGRADE}Content-Length: 0\r\n\r\n");
        assert_eq!(status(&request), "101");
    }

    #[test]
    fn リレーの情報に_cors_のヘッダーを付ける() {
        let request = "GET / HTTP/1.1\r\nHost: relay.example\r\n\
            Accept: application/nostr+json\r\n\r\n";
        let (answer, response) = exchange(&Config::default(), request);
        assert_eq!(answer, Some(Answer::Finished));
        let (head, body) = response.split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with("HTTP/1.1 200 "));
        for name in ["Origin", "Headers", "Methods"] {
            assert!(head.contains(&format!("\r\nAccess-Control-Allow-{name}: ")));
        }
        assert!(head.contains("\r\nContent-Type: application/nostr+json\r\n"));
        assert!(head.contains("\r\nConnection: close"));
        assert!(serde_json::from_str::<serde_json::Value>(body).is_ok());

        let (_, head_only) = exchange(&Config::default(), &request.replace("GET", "HEAD"));
        assert_eq!(head_only.strip_suffix("\r\n\r\n"), Some(head));
    }

    #[test]
    fn アップグレードでも情報でもない要求に答える() {
        let status_of = |method: &str| {
            status(&format!(
                "{method} / HTTP/1.1\r\nHost: relay.example\r\n\r\n"
            ))
        };
        assert_eq!(status_of("GET"), "426");
        assert_eq!(status_of("HEAD"), "426");
        assert_eq!(status_of("OPTIONS"), "204");
        assert_eq!(status_of("POST"), "405");
        assert_eq!(status("nonsense\r\n\r\n"), "400");
    }

    #[test]
    fn 接続元が決まらない要求と_上限を超えた接続元を断る() {
        let mut config = Config::default();
        config.server.client_ip_header = "x-real-ip".to_owned();
        config.server.trusted_proxies = vec![IpAddr::from([127, 0, 0, 1])];
        let request =
            |lines: &str| format!("GET / HTTP/1.1\r\nHost: relay.example\r\n{UPGRADE}{lines}\r\n");
        let refused = [
            String::new(),
            "X-Real-IP: 192.0.2.1\r\nX-Real-IP: 192.0.2.2\r\n".to_owned(),
        ];
        for lines in refused {
            let (answer, response) = exchange(&config, &request(&lines));
            assert_eq!(answer, Some(Answer::Finished));
            assert!(response.starts_with("HTTP/1.1 400 "), "{response}");
        }

        let rules = HandshakeRules::new(&config).unwrap();
        let mut out = Vec::new();
        let mut seen = None;
        let answer = rules.answer(
            request("X-Real-IP: 192.0.2.1\r\n").as_bytes(),
            IpAddr::from([127, 0, 0, 1]),
            |source| {
                seen = Some(source);
                false
            },
            &mut out,
        );
        assert_eq!(answer, Some(Answer::Finished));
        assert_eq!(seen, Some(IpAddr::from([192, 0, 2, 1])));
        assert!(out.starts_with(b"HTTP/1.1 429 "));
    }
}
