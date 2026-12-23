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
    verify_schnorr,
};
pub use filter::{Filter, FilterError, FilterField, FilterLimits, TagFilter};
pub use hyperloglog::HyperLogLog;
pub use kind::{KIND_DELETION, KindClass, classify};
pub use message::{
    ClientMessage, ClientMessageError, ErrorReply, InvalidSubscriptionId, MessageErrorKind,
    MessageLimits, RelayMessage, Request, RequestKind, SubscriptionId,
};
