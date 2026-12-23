#![deny(unsafe_code)]

mod cleanup;
mod error;
mod keys;
mod query;
mod record;
mod snapshot;
mod store;
mod verify;
mod viewer;
mod write;

pub use cleanup::Cleaned;
pub use error::StoreError;
pub use query::{Completeness, Count, Progress, Query};
pub use record::Record;
pub use snapshot::Snapshot;
pub use store::{DatabaseStats, Durability, Stats, Store, StoreOptions};
pub use viewer::{ReadRules, Readers, Viewer, Visibility};
pub use write::{WriteOutcome, Written};

pub type Result<T> = std::result::Result<T, StoreError>;
