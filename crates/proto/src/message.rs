mod client;
mod plain;
mod relay;

pub use client::{
    ClientMessage, ClientMessageError, ErrorReply, MessageErrorKind, MessageLimits, Request,
    RequestKind, SyncMessage, SyncRequest,
};
pub use relay::{EoseHint, RelayMessage};

use std::borrow::Borrow;
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SubscriptionId(Box<str>);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(
    "subscription id must be 1 to {} characters",
    SubscriptionId::MAX_CHARS
)]
pub struct InvalidSubscriptionId;

impl SubscriptionId {
    pub const MAX_CHARS: usize = 64;

    pub fn new(id: &str) -> Result<Self, InvalidSubscriptionId> {
        let fits = id.len() <= Self::MAX_CHARS
            || (id.len() <= Self::MAX_CHARS * 4 && id.chars().count() <= Self::MAX_CHARS);
        if id.is_empty() || !fits {
            return Err(InvalidSubscriptionId);
        }
        Ok(Self(id.into()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_boxed_str(self) -> Box<str> {
        self.0
    }
}

impl fmt::Display for SubscriptionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for SubscriptionId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl Borrow<str> for SubscriptionId {
    fn borrow(&self) -> &str {
        &self.0
    }
}
