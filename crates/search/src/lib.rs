#![forbid(unsafe_code)]

mod arena;
mod block;
mod bytes;
mod cost;
mod error;
mod grams;
mod memory;
mod merge;
mod normalize;
mod query;
mod search;
mod segment;
mod steps;
#[cfg(test)]
mod tests;
mod writer;

pub use crate::{
    error::{AddError, Error, SegmentError},
    grams::MAX_GRAMS_PER_DOCUMENT,
    memory::MemoryIndex,
    merge::Merger,
    normalize::NormalizedText,
    query::{Extension, Query},
    search::{Limits, Search, Source},
    segment::Segment,
};
