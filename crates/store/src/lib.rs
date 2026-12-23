#![deny(unsafe_code)]

mod cleanup;
mod error;
mod gift_wrap;
mod keys;
mod query;
mod record;
mod snapshot;
mod store;
mod vanish;
mod verify;
mod write;

pub use cleanup::Cleaned;
pub use error::StoreError;
pub use query::{Count, Progress, Query};
pub use record::Record;
pub use snapshot::Snapshot;
pub use store::{DatabaseStats, Durability, Stats, Store, StoreOptions};
pub use vanish::{VanishOutcome, VanishWritten};
pub use write::{WriteOutcome, Written};

pub type Result<T> = std::result::Result<T, StoreError>;
