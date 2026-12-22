#![deny(unsafe_code)]

mod error;
mod keys;
mod query;
mod record;
mod store;
mod verify;
mod write;

pub use error::StoreError;
pub use query::{Count, Progress, Query};
pub use record::Record;
pub use store::{DatabaseStats, Durability, Stats, Store, StoreOptions};
pub use write::WriteOutcome;

pub type Result<T> = std::result::Result<T, StoreError>;
