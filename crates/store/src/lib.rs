#![deny(unsafe_code)]

mod cleanup;
mod error;
mod export;
mod keys;
mod kind_counts;
mod query;
mod read_only;
mod record;
mod snapshot;
mod store;
mod verify;
mod write;
mod writer_lock;

pub use cleanup::Cleaned;
pub use error::StoreError;
pub use export::Export;
pub use query::{Completeness, Count, Progress, Query};
pub use read_only::ReadOnlyStore;
pub use record::Record;
pub use snapshot::Snapshot;
pub use store::{DatabaseStats, Durability, Stats, Store, StoreOptions};
pub use write::{WriteOutcome, Written};

pub type Result<T> = std::result::Result<T, StoreError>;
