use base64::Engine as _;
use base64::alphabet;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use sabotenic_proto::{Event, EventLimits, Pubkey, hex};
use sabotenic_ws::{Request, SingleHeader};
use sha2::{Digest as _, Sha256};

use crate::moderation::Key;

pub const TIME_TOLERANCE_SECS: u64 = 60;
const SCHEME: &str = "Nostr";
const HTTP_AUTH_KIND: u16 = 27235;
const METHOD: &str = "POST";
const EVENT_LIMITS: EventLimits = EventLimits {
    max_bytes: 8 * 1024,
    max_tags: 16,
    max_tag_elements: 16,
    max_total_tag_elements: 64,
};
const BASE64: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum AuthorizationError {
    #[error("no Authorization header")]
    Missing,
    #[error("more than one Authorization header")]
    Duplicate,
    #[error("Authorization header is not `Nostr <base64>`")]
    Scheme,
    #[error("Authorization header does not have a valid event")]
    Malformed,
    #[error("authorization event is not of kind {HTTP_AUTH_KIND}")]
    Kind,
    #[error("authorization event is too far from the current time")]
    Time,
    #[error("`u` tag is not the public URL of this relay")]
    Url,
    #[error("`method` tag is not the method of the request")]
    Method,
    #[error("`payload` tag is missing or malformed")]
    Payload,
    #[error("authorization event has a wrong ID")]
    Id,
    #[error("authorization event has a wrong signature")]
    Signature,
    #[error("public key is not in management.admins")]
    NotAnAdmin,
    #[error("body does not match the `payload` tag")]
    Body,
    #[error("authorization event was already used, or may have been used")]
    Used,
    #[error("too many authorizations from this source failed")]
    TooManyFailures,
}

impl AuthorizationError {
    pub fn is_found_by_hashing_or_verifying(self) -> bool {
        matches!(
            self,
            Self::Id | Self::Signature | Self::NotAnAdmin | Self::Body | Self::Used
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Authorization {
    pub admin: Key,
    pub id: Key,
    pub created_at: u64,
    payload: [u8; 32],
}

impl Authorization {
    pub fn covers(&self, body: &[u8]) -> bool {
        Sha256::digest(body).as_slice() == self.payload
    }
}

#[derive(Debug)]
pub struct Verifier {
    admins: Vec<Pubkey>,
    urls: Vec<String>,
}

impl Verifier {
    pub fn new(admins: Vec<Pubkey>, urls: Vec<String>) -> Self {
        Self { admins, urls }
    }

    pub fn verify(
        &self,
        request: &Request<'_>,
        now: u64,
    ) -> Result<Authorization, AuthorizationError> {
        if request.method() != METHOD {
            return Err(AuthorizationError::Method);
        }
        if request.target() != "/" {
            return Err(AuthorizationError::Url);
        }
        let event = event_in(request)?;
        if event.kind != HTTP_AUTH_KIND {
            return Err(AuthorizationError::Kind);
        }
        if event.created_at.abs_diff(now) > TIME_TOLERANCE_SECS {
            return Err(AuthorizationError::Time);
        }
        let url = only_value(&event, "u").ok_or(AuthorizationError::Url)?;
        if !self.urls.iter().any(|known| known == url) {
            return Err(AuthorizationError::Url);
        }
        if only_value(&event, "method") != Some(METHOD) {
            return Err(AuthorizationError::Method);
        }
        let payload = only_value(&event, "payload")
            .and_then(|digest| hex::decode(digest.as_bytes()))
            .ok_or(AuthorizationError::Payload)?;
        event
            .verify_id(&mut Vec::new())
            .map_err(|_| AuthorizationError::Id)?;
        event
            .verify_signature_of_claimed_id()
            .map_err(|_| AuthorizationError::Signature)?;
        if !self.admins.contains(&event.pubkey) {
            return Err(AuthorizationError::NotAnAdmin);
        }
        Ok(Authorization {
            admin: event.pubkey.into(),
            id: event.id.into(),
            created_at: event.created_at,
            payload,
        })
    }
}

fn event_in(request: &Request<'_>) -> Result<Event, AuthorizationError> {
    let value = match request.unique_header("authorization") {
        SingleHeader::One(value) => value,
        SingleHeader::Missing => return Err(AuthorizationError::Missing),
        SingleHeader::Duplicate => return Err(AuthorizationError::Duplicate),
    };
    let (scheme, token) = std::str::from_utf8(value)
        .ok()
        .and_then(|value| value.split_once(' '))
        .ok_or(AuthorizationError::Scheme)?;
    if !scheme.eq_ignore_ascii_case(SCHEME) {
        return Err(AuthorizationError::Scheme);
    }
    let json = BASE64
        .decode(token.trim_start_matches(' '))
        .map_err(|_| AuthorizationError::Malformed)?;
    Event::from_json(&json, &EVENT_LIMITS).map_err(|_| AuthorizationError::Malformed)
}

fn only_value<'e>(event: &'e Event, name: &str) -> Option<&'e str> {
    let mut named = event
        .tags
        .iter()
        .filter(|tag| tag.first().is_some_and(|first| first == name));
    let tag = named.next()?;
    match (tag.as_slice(), named.next()) {
        ([_, value], None) => Some(value),
        _ => None,
    }
}
