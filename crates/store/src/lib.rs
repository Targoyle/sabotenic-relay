#![deny(unsafe_code)]

mod ban;
mod cleanup;
mod error;
mod export;
mod gift_wrap;
mod judge;
mod keys;
mod kind_counts;
mod optional_db;
mod query;
mod read_only;
mod record;
mod scan;
mod size;
mod snapshot;
mod store;
mod vanish;
mod verify;
mod viewer;
mod write;
mod writer_lock;

pub use cleanup::{Cleaned, Fate, TagSweep};
pub use error::StoreError;
pub use export::Export;
pub use judge::{Addition, Consequences, Judge, LedgerEntry, Removal, Stored};
pub use query::{Completeness, Count, Progress, Query};
pub use read_only::ReadOnlyStore;
pub use record::Record;
pub use size::stored_bytes;
pub use snapshot::{LedgerRow, Snapshot};
pub use store::{DatabaseStats, Durability, Space, Stats, Store, StoreOptions};
pub use viewer::{GroupRules, ReadRules, Readers, Viewer, Visibility};
pub use write::{Judged, WriteItem, WriteOutcome, Written, writing_cost};

pub type Result<T> = std::result::Result<T, StoreError>;
