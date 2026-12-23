use crate::close::CloseCode;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ProtocolError {
    #[error("received an unmasked frame from a client")]
    UnmaskedFrame,
    #[error("received a masked frame from a server")]
    MaskedFrame,
    #[error("reserved bits are set")]
    ReservedBits,
    #[error("undefined opcode: {0:#x}")]
    UnknownOpcode(u8),
    #[error("control frame is fragmented")]
    FragmentedControl,
    #[error("control frame exceeds 125 bytes")]
    ControlTooLong,
    #[error("length is not in the shortest form")]
    NonMinimalLength,
    #[error("most significant bit of the 64-bit length is set")]
    LengthOverflow,
    #[error("received a continuation frame outside a message")]
    UnexpectedContinuation,
    #[error("another message started in the middle of a fragmented message")]
    ExpectedContinuation,
    #[error("invalid UTF-8")]
    InvalidUtf8,
    #[error("close frame payload is only 1 byte")]
    ClosePayloadLength,
    #[error("invalid close code: {0}")]
    CloseCode(u16),
    #[error("message is too large")]
    MessageTooLarge,
}

impl ProtocolError {
    pub const fn close_code(self) -> CloseCode {
        match self {
            Self::InvalidUtf8 => CloseCode::INVALID_PAYLOAD,
            Self::MessageTooLarge => CloseCode::MESSAGE_TOO_BIG,
            _ => CloseCode::PROTOCOL_ERROR,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("control frame payload must be at most 125 bytes")]
pub struct ControlTooLong;
