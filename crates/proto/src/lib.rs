#![forbid(unsafe_code)]

mod de;
mod json;

pub mod event;
pub mod filter;
pub mod hex;
pub mod hyperloglog;
pub mod kind;
pub mod message;
#[cfg(feature = "signing")]
pub mod signing;

pub use event::{
    Event, EventError, EventField, EventLimits, EventView, Id, Pubkey, Sig, VerifyError,
    embeds_protected_event, verify_schnorr,
};
pub use filter::{Filter, FilterError, FilterField, FilterLimits, TagFilter};
pub use hyperloglog::HyperLogLog;
pub use kind::{
    KIND_AUTHENTICATION, KIND_DELETION, KIND_GENERIC_REPOST, KIND_GIFT_WRAP, KIND_REPOST,
    KIND_VANISH, KindClass, classify,
};
pub use message::{
    ClientMessage, ClientMessageError, EoseHint, ErrorReply, InvalidSubscriptionId,
    MessageErrorKind, MessageLimits, RelayMessage, Request, RequestKind, SubscriptionId,
    SyncMessage, SyncRequest,
};
