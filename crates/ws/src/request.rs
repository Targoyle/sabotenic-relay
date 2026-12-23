use base64::Engine as _;
use base64::alphabet;
use base64::engine::DecodePaddingMode;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig, STANDARD};
use sha1::{Digest as _, Sha1};

use crate::deflate::{self, DeflateOffer};
use crate::syntax::{is_token, trim};

pub const DEFAULT_MAX_HEAD_BYTES: usize = 8 * 1024;

pub const MAX_HEADERS: usize = 64;

const ACCEPT_GUID: &[u8] = b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

const BASE64_IGNORING_UNUSED_BITS: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new()
        .with_decode_allow_trailing_bits(true)
        .with_decode_padding_mode(DecodePaddingMode::RequireCanonical),
);

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RequestError {
    #[error("request head is too large")]
    HeadTooLarge,
    #[error("too many headers")]
    TooManyHeaders,
    #[error("unsupported HTTP version")]
    UnsupportedVersion,
    #[error("malformed HTTP request")]
    Malformed,
    #[error("missing or duplicate Host header")]
    Host,
}

impl RequestError {
    pub const fn status(self) -> u16 {
        match self {
            Self::HeadTooLarge | Self::TooManyHeaders => 431,
            Self::UnsupportedVersion => 505,
            Self::Malformed | Self::Host => 400,
        }
    }

    pub const fn headers(self) -> &'static [(&'static str, &'static str)] {
        &[("Connection", "close")]
    }
}

impl From<httparse::Error> for RequestError {
    fn from(error: httparse::Error) -> Self {
        match error {
            httparse::Error::TooManyHeaders => Self::TooManyHeaders,
            httparse::Error::Version => Self::UnsupportedVersion,
            _ => Self::Malformed,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum UpgradeError {
    #[error("upgrade method is not GET")]
    Method,
    #[error("upgrade requires HTTP/1.1")]
    HttpVersion,
    #[error("missing Upgrade: websocket")]
    MissingUpgrade,
    #[error("missing upgrade in Connection")]
    MissingConnection,
    #[error("upgrade request has a body")]
    Body,
    #[error("unsupported WebSocket version")]
    Version,
    #[error("invalid Sec-WebSocket-Key")]
    Key,
    #[error("malformed Sec-WebSocket-Extensions")]
    Extensions,
}

impl UpgradeError {
    pub const fn status(self) -> u16 {
        match self {
            Self::Method => 405,
            Self::MissingUpgrade | Self::Version => 426,
            Self::HttpVersion
            | Self::MissingConnection
            | Self::Body
            | Self::Key
            | Self::Extensions => 400,
        }
    }

    pub const fn headers(self) -> &'static [(&'static str, &'static str)] {
        match self.status() {
            405 => &[("Allow", "GET"), ("Connection", "close")],
            426 => &[
                ("Connection", "Upgrade, close"),
                ("Upgrade", "websocket"),
                ("Sec-WebSocket-Version", "13"),
            ],
            _ => &[("Connection", "close")],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum BodyLengthError {
    #[error("Transfer-Encoding is not supported")]
    TransferEncoding,
    #[error("missing Content-Length")]
    Missing,
    #[error("invalid or duplicate Content-Length")]
    Invalid,
}

impl BodyLengthError {
    pub const fn status(self) -> u16 {
        match self {
            Self::TransferEncoding => 501,
            Self::Missing => 411,
            Self::Invalid => 400,
        }
    }
}

pub fn parse_request(
    buf: &[u8],
    max_head_bytes: usize,
) -> Result<Option<Request<'_>>, RequestError> {
    let head = buf.get(..max_head_bytes).unwrap_or(buf);
    let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
    let mut parsed = httparse::Request::new(&mut headers);
    let httparse::Status::Complete(head_len) = parsed.parse(head)? else {
        return if head.len() == max_head_bytes {
            Err(RequestError::HeadTooLarge)
        } else {
            Ok(None)
        };
    };
    let (Some(method), Some(target), Some(minor_version)) =
        (parsed.method, parsed.path, parsed.version)
    else {
        return Err(RequestError::Malformed);
    };
    let header_count = parsed.headers.len();
    let request = Request {
        method,
        target,
        minor_version,
        head_len,
        headers,
        header_count,
    };
    match request.unique_header("host") {
        SingleHeader::One(_) => Ok(Some(request)),
        SingleHeader::Missing if minor_version == 0 => Ok(Some(request)),
        SingleHeader::Missing | SingleHeader::Duplicate => Err(RequestError::Host),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SingleHeader<'b> {
    Missing,
    One(&'b [u8]),
    Duplicate,
}

#[derive(Clone, Debug)]
pub struct Request<'b> {
    method: &'b str,
    target: &'b str,
    minor_version: u8,
    head_len: usize,
    headers: [httparse::Header<'b>; MAX_HEADERS],
    header_count: usize,
}

impl<'b> Request<'b> {
    pub fn head_len(&self) -> usize {
        self.head_len
    }

    pub fn method(&self) -> &'b str {
        self.method
    }

    pub fn target(&self) -> &'b str {
        self.target
    }

    pub fn path(&self) -> &'b str {
        self.path_and_query().0
    }

    pub fn query(&self) -> Option<&'b str> {
        self.path_and_query().1
    }

    fn path_and_query(&self) -> (&'b str, Option<&'b str>) {
        let (before, query) = match self.target.split_once('?') {
            Some((before, query)) => (before, Some(query)),
            None => (self.target, None),
        };
        let path = match before.split_once("://") {
            Some((_, rest)) if !before.starts_with('/') => rest
                .find('/')
                .and_then(|start| rest.get(start..))
                .unwrap_or("/"),
            _ => before,
        };
        (path, query)
    }

    pub fn minor_version(&self) -> u8 {
        self.minor_version
    }

    pub fn headers(&self) -> impl Iterator<Item = (&'b str, &'b [u8])> + '_ {
        self.headers
            .iter()
            .take(self.header_count)
            .map(|header| (header.name, trim(header.value)))
    }

    pub fn header_values<'s>(&'s self, name: &'s str) -> impl Iterator<Item = &'b [u8]> + 's {
        self.headers()
            .filter(move |(found, _)| found.eq_ignore_ascii_case(name))
            .map(|(_, value)| value)
    }

    pub fn header(&self, name: &str) -> Option<&'b [u8]> {
        self.header_values(name).next()
    }

    pub fn unique_header(&self, name: &str) -> SingleHeader<'b> {
        let mut values = self.header_values(name);
        match (values.next(), values.next()) {
            (None, _) => SingleHeader::Missing,
            (Some(value), None) => SingleHeader::One(value),
            (Some(_), Some(_)) => SingleHeader::Duplicate,
        }
    }

    pub fn host(&self) -> Option<&'b [u8]> {
        self.header("host")
    }

    pub fn origin(&self) -> Option<&'b [u8]> {
        self.header("origin")
    }

    pub fn user_agent(&self) -> Option<&'b [u8]> {
        self.header("user-agent")
    }

    pub fn accept(&self) -> impl Iterator<Item = &'b [u8]> + '_ {
        self.header_values("accept")
    }

    pub fn accepts(&self, media_type: &str) -> bool {
        self.list_items("accept")
            .any(|item| names_media_type(item, media_type))
    }

    pub fn x_forwarded_for(&self) -> impl Iterator<Item = &'b [u8]> + '_ {
        self.header_values("x-forwarded-for")
    }

    pub fn last_x_forwarded_for(&self) -> SingleHeader<'b> {
        self.x_forwarded_for()
            .last()
            .and_then(|line| line.rsplit(|&b| b == b',').next())
            .map_or(SingleHeader::Missing, |item| SingleHeader::One(trim(item)))
    }

    pub fn forwarded(&self) -> impl Iterator<Item = &'b [u8]> + '_ {
        self.header_values("forwarded")
    }

    pub fn x_real_ip(&self) -> SingleHeader<'b> {
        self.unique_header("x-real-ip")
    }

    pub fn cf_connecting_ip(&self) -> SingleHeader<'b> {
        self.unique_header("cf-connecting-ip")
    }

    pub fn subprotocols(&self) -> impl Iterator<Item = &'b str> + '_ {
        self.list_items("sec-websocket-protocol")
            .filter(|item| is_token(item))
            .filter_map(|item| std::str::from_utf8(item).ok())
    }

    pub fn deflate_offers(&self) -> impl Iterator<Item = DeflateOffer> + '_ {
        self.header_values("sec-websocket-extensions")
            .flat_map(deflate::offers)
    }

    fn list_items<'s>(&'s self, name: &'s str) -> impl Iterator<Item = &'b [u8]> + 's {
        self.header_values(name)
            .flat_map(|value| value.split(|&b| b == b','))
            .map(trim)
            .filter(|item| !item.is_empty())
    }

    fn list_contains(&self, name: &str, wanted: &str) -> bool {
        self.list_items(name)
            .any(|item| item.eq_ignore_ascii_case(wanted.as_bytes()))
    }

    pub fn has_media_type(&self, media_type: &str) -> bool {
        match self.unique_header("content-type") {
            SingleHeader::One(value) => names_media_type(value, media_type),
            SingleHeader::Missing | SingleHeader::Duplicate => false,
        }
    }

    pub fn body_length(&self) -> Result<u64, BodyLengthError> {
        if self.header("transfer-encoding").is_some() {
            return Err(BodyLengthError::TransferEncoding);
        }
        match self.unique_header("content-length") {
            SingleHeader::One(digits) => parse_length(digits).ok_or(BodyLengthError::Invalid),
            SingleHeader::Duplicate => Err(BodyLengthError::Invalid),
            SingleHeader::Missing => Err(BodyLengthError::Missing),
        }
    }

    pub fn expects_continue(&self) -> bool {
        self.minor_version >= 1 && self.list_contains("expect", "100-continue")
    }

    fn announces_body(&self) -> bool {
        self.header("transfer-encoding").is_some()
            || self.header_values("content-length").any(|len| len != b"0")
    }

    pub fn upgrade(&self) -> Result<Option<Upgrade>, UpgradeError> {
        let wants_websocket = self.list_contains("upgrade", "websocket");
        if !wants_websocket && self.header("sec-websocket-key").is_none() {
            return Ok(None);
        }
        if self.method != "GET" {
            return Err(UpgradeError::Method);
        }
        if self.minor_version < 1 {
            return Err(UpgradeError::HttpVersion);
        }
        if !wants_websocket {
            return Err(UpgradeError::MissingUpgrade);
        }
        if !self.list_contains("connection", "upgrade") {
            return Err(UpgradeError::MissingConnection);
        }
        if self.announces_body() {
            return Err(UpgradeError::Body);
        }
        if self.unique_header("sec-websocket-version") != SingleHeader::One(b"13") {
            return Err(UpgradeError::Version);
        }
        let key = match self.unique_header("sec-websocket-key") {
            SingleHeader::One(key) if is_valid_key(key) => key,
            _ => return Err(UpgradeError::Key),
        };
        if !self
            .header_values("sec-websocket-extensions")
            .all(deflate::is_well_formed)
        {
            return Err(UpgradeError::Extensions);
        }
        Ok(Some(Upgrade {
            accept: accept_key(key),
        }))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Upgrade {
    pub(crate) accept: [u8; 28],
}

fn names_media_type(value: &[u8], media_type: &str) -> bool {
    let name = value.split(|&b| b == b';').next().unwrap_or_default();
    trim(name).eq_ignore_ascii_case(media_type.as_bytes())
}

fn parse_length(digits: &[u8]) -> Option<u64> {
    let is_number = !digits.is_empty() && digits.iter().all(u8::is_ascii_digit);
    is_number
        .then(|| std::str::from_utf8(digits).ok()?.parse().ok())
        .flatten()
}

fn is_valid_key(key: &[u8]) -> bool {
    let mut decoded = [0; 18];
    key.len() == 24 && BASE64_IGNORING_UNUSED_BITS.decode_slice(key, &mut decoded) == Ok(16)
}

pub fn accept_key(key: &[u8]) -> [u8; 28] {
    let digest = Sha1::new()
        .chain_update(key)
        .chain_update(ACCEPT_GUID)
        .finalize();
    let mut out = [0; 28];
    let written = STANDARD.encode_slice(digest, &mut out);
    debug_assert_eq!(written, Ok(28));
    out
}
