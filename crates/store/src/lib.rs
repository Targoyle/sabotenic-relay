#![deny(unsafe_code)]

mod cleanup;
mod error;
mod gift_wrap;
mod judge;
mod keys;
mod query;
mod record;
mod size;
mod snapshot;
mod store;
mod vanish;
mod verify;
mod viewer;
mod write;

pub use cleanup::{Cleaned, TagSweep};
pub use error::StoreError;
pub use judge::{Addition, Consequences, Judge, LedgerEntry, Removal, Stored};
pub use query::{Completeness, Count, Progress, Query};
pub use record::Record;
pub use size::stored_bytes;
pub use snapshot::{LedgerRow, Snapshot};
pub use store::{DatabaseStats, Durability, Space, Stats, Store, StoreOptions};
pub use viewer::{GroupRules, ReadRules, Readers, Viewer, Visibility};
pub use write::{Judged, WriteItem, WriteOutcome, Written, writing_cost};

pub type Result<T> = std::result::Result<T, StoreError>;
