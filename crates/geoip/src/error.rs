#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DatabaseError {
    #[error("no MMDB metadata found")]
    MissingMetadata,
    #[error("metadata field {0} is missing, duplicated or not a number")]
    MetadataValue(&'static str),
    #[error("unsupported format version: {0}")]
    FormatVersion(u64),
    #[error("unsupported record size: {0} bits")]
    RecordSize(u64),
    #[error("unsupported IP version: {0}")]
    IpVersion(u64),
    #[error("search tree is shorter than the metadata says")]
    TreeTooShort,
    #[error("no separator between the search tree and the data")]
    MissingSeparator,
    #[error("search tree points outside the data")]
    RecordOutOfRange,
    #[error("search tree does not end within the bits of an address")]
    TreeTooDeep,
    #[error("data field is out of range")]
    FieldOutOfRange,
    #[error("type or size of a data field does not match the format")]
    MalformedField,
    #[error("pointer points to another pointer")]
    PointerToPointer,
    #[error("country information does not have the expected type")]
    UnexpectedType,
    #[error("work needed to read the data exceeds the limit")]
    TooMuchWork,
}
