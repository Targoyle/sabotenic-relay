use crate::request::Upgrade;
use crate::syntax::{is_field_value, is_token};

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ResponseError {
    #[error("invalid status code: {0}")]
    Status(u16),
    #[error("invalid character in a header name")]
    HeaderName,
    #[error("invalid character in a header value")]
    HeaderValue,
    #[error("header is added automatically and must not be given")]
    ReservedHeader,
    #[error("body given for a status code that cannot have one")]
    BodyNotAllowed,
}

const RESERVED: &[&str] = &["content-length", "transfer-encoding"];

const RESERVED_ON_UPGRADE: &[&str] = &["upgrade", "connection", "sec-websocket-accept"];

pub fn write_response(
    out: &mut Vec<u8>,
    status: u16,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Result<(), ResponseError> {
    write_response_head(out, status, headers, body.len())?;
    out.extend_from_slice(body);
    Ok(())
}

pub fn write_response_head(
    out: &mut Vec<u8>,
    status: u16,
    headers: &[(&str, &str)],
    body_len: usize,
) -> Result<(), ResponseError> {
    if !(200..=599).contains(&status) {
        return Err(ResponseError::Status(status));
    }
    let has_body = !matches!(status, 204 | 304);
    if !has_body && body_len != 0 {
        return Err(ResponseError::BodyNotAllowed);
    }
    check_headers(headers, &[RESERVED])?;

    out.extend_from_slice(b"HTTP/1.1 ");
    out.extend_from_slice(status.to_string().as_bytes());
    out.push(b' ');
    out.extend_from_slice(reason(status).as_bytes());
    out.extend_from_slice(b"\r\n");
    write_headers(out, headers);
    if has_body {
        write_headers(out, &[("Content-Length", &body_len.to_string())]);
    }
    out.extend_from_slice(b"\r\n");
    Ok(())
}

impl Upgrade {
    pub fn accept(&self) -> &[u8] {
        &self.accept
    }

    pub fn write_response(
        &self,
        out: &mut Vec<u8>,
        headers: &[(&str, &str)],
    ) -> Result<(), ResponseError> {
        check_headers(headers, &[RESERVED, RESERVED_ON_UPGRADE])?;
        out.extend_from_slice(
            b"HTTP/1.1 101 Switching Protocols\r\n\
              Upgrade: websocket\r\n\
              Connection: Upgrade\r\n\
              Sec-WebSocket-Accept: ",
        );
        out.extend_from_slice(&self.accept);
        out.extend_from_slice(b"\r\n");
        write_headers(out, headers);
        out.extend_from_slice(b"\r\n");
        Ok(())
    }
}

fn check_headers(headers: &[(&str, &str)], reserved: &[&[&str]]) -> Result<(), ResponseError> {
    for (name, value) in headers {
        if !is_token(name.as_bytes()) {
            return Err(ResponseError::HeaderName);
        }
        if !is_field_value(value.as_bytes()) {
            return Err(ResponseError::HeaderValue);
        }
        let mut reserved = reserved.iter().flat_map(|names| names.iter());
        if reserved.any(|reserved| reserved.eq_ignore_ascii_case(name)) {
            return Err(ResponseError::ReservedHeader);
        }
    }
    Ok(())
}

fn write_headers(out: &mut Vec<u8>, headers: &[(&str, &str)]) {
    for (name, value) in headers {
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(b": ");
        out.extend_from_slice(value.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        406 => "Not Acceptable",
        408 => "Request Timeout",
        411 => "Length Required",
        413 => "Content Too Large",
        414 => "URI Too Long",
        415 => "Unsupported Media Type",
        426 => "Upgrade Required",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        503 => "Service Unavailable",
        505 => "HTTP Version Not Supported",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UPGRADE: Upgrade = Upgrade { accept: [b'x'; 28] };

    fn assert_rejected(headers: &[(&str, &str)], expected: ResponseError) {
        let mut out = b"before".to_vec();
        assert_eq!(
            write_response(&mut out, 200, headers, b""),
            Err(expected),
            "{headers:?}"
        );
        assert_eq!(
            UPGRADE.write_response(&mut out, headers),
            Err(expected),
            "{headers:?}"
        );
        assert_eq!(out, b"before");
    }

    #[test]
    fn header_injection_is_rejected() {
        for value in ["a\r\nX: y", "a\nb", "a\rb", "a\0", "\x7f"] {
            assert_rejected(&[("A", "ok"), ("B", value)], ResponseError::HeaderValue);
        }
        for name in ["", "A B", "A:", "A\r\n", "あ"] {
            assert_rejected(&[(name, "x")], ResponseError::HeaderName);
        }
        assert_rejected(&[("content-LENGTH", "1")], ResponseError::ReservedHeader);
        assert_rejected(&[("Transfer-Encoding", "x")], ResponseError::ReservedHeader);
        let mut out = Vec::new();
        assert_eq!(
            UPGRADE.write_response(&mut out, &[("connection", "close")]),
            Err(ResponseError::ReservedHeader)
        );
        assert!(out.is_empty());
    }

    #[test]
    fn status_and_body_rules() {
        let mut out = Vec::new();
        for status in [0, 101, 199, 600] {
            assert_eq!(
                write_response(&mut out, status, &[], b""),
                Err(ResponseError::Status(status))
            );
        }
        assert_eq!(
            write_response(&mut out, 204, &[], b"x"),
            Err(ResponseError::BodyNotAllowed)
        );
        assert!(out.is_empty());

        write_response(&mut out, 204, &[("Access-Control-Allow-Origin", "*")], b"").unwrap();
        assert_eq!(
            out,
            b"HTTP/1.1 204 No Content\r\nAccess-Control-Allow-Origin: *\r\n\r\n"
        );

        write_response_head(&mut out, 599, &[], 12).unwrap();
        assert!(out.ends_with(b"\r\n\r\nHTTP/1.1 599 \r\nContent-Length: 12\r\n\r\n"));
    }
}
