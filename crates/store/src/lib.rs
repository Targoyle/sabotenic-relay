#![deny(unsafe_code)]

mod ban;
mod cleanup;
mod error;
mod keys;
mod query;
mod record;
mod size;
mod snapshot;
mod store;
mod verify;
mod viewer;
mod write;

pub use cleanup::Cleaned;
pub use error::StoreError;
pub use query::{Completeness, Count, Progress, Query};
pub use record::Record;
pub use size::stored_bytes;
pub use snapshot::Snapshot;
pub use store::{DatabaseStats, Durability, Space, Stats, Store, StoreOptions};
pub use viewer::{ReadRules, Readers, Viewer, Visibility};
pub use write::{WriteOutcome, Written, writing_cost};

pub type Result<T> = std::result::Result<T, StoreError>;
