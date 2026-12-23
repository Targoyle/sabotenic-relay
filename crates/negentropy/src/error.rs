use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum AddError {
    #[error("item set is full ({max} items)")]
    Full { max: usize },
    #[error("created_at {0} is reserved by the protocol")]
    ReservedTimestamp(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("frame size limit of {given} bytes is below the minimum of {min} bytes")]
pub struct FrameLimitError {
    pub given: usize,
    pub min: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum MessageError {
    #[error("message is empty")]
    Empty,
    #[error("first byte {0:#04x} is not a protocol version")]
    NotAVersion(u8),
    #[error("peer only supports protocol version {0:#04x}")]
    UnsupportedVersion(u8),
    #[error("message ends in the middle of {0}")]
    Truncated(&'static str),
    #[error("varint does not fit in 64 bits")]
    VarintTooLarge,
    #[error("varint has leading zero digits")]
    VarintNotMinimal,
    #[error("ID prefix of {0} bytes is longer than an ID")]
    IdPrefixTooLong(u64),
    #[error("timestamp of a range bound is out of range")]
    TimestampOutOfRange,
    #[error("upper bound of a range is below its lower bound")]
    RangeReversed,
    #[error("range follows the range that ends at infinity")]
    RangeAfterInfinity,
    #[error("unknown range mode: {0}")]
    UnknownMode(u64),
    #[error("ID list declares {declared} IDs but only {available} bytes follow")]
    IdListTooLong { declared: u64, available: usize },
}
