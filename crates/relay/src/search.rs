mod folder;
mod index;
mod indexer;
mod inspection;
mod merge_choice;
mod query;
mod segment_file;
#[cfg(test)]
mod tests;

pub use folder::{Folder, has_segments};
pub use index::SearchIndex;
pub use indexer::{Indexer, IndexerError, IndexerOptions};
pub use query::{SearchError, SearchQuery};

use std::borrow::Cow;

use serde::Deserialize;

#[derive(Deserialize)]
struct WithContent<'a> {
    #[serde(borrow)]
    content: Cow<'a, str>,
}

fn content_of(event_json: &[u8]) -> Result<Cow<'_, str>, serde_json::Error> {
    serde_json::from_slice::<WithContent<'_>>(event_json).map(|event| event.content)
}
