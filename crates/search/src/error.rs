use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum SegmentError {
    #[error("not a segment")]
    NotASegment,
    #[error("unsupported format version: {0}")]
    UnsupportedFormat(u32),
    #[error(
        "rules for normalizing text and extracting grams differ from those used to build the segment"
    )]
    DifferentTextRules,
    #[error("segment is corrupt ({0})")]
    Corrupt(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum Error {
    #[error("cannot read the segment starting at document id {first_id}: {reason}")]
    BrokenSegment { first_id: u64, reason: SegmentError },
    #[error("range of document ids overlaps another")]
    OverlappingSources,
    #[error("too many documents for one segment")]
    TooManyDocuments,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum AddError {
    #[error("document id {id} is not greater than the last added id {last}")]
    NotNewer { id: u64, last: u64 },
    #[error("in-memory index is full")]
    Full,
}
