use crate::close::CloseCode;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ProtocolError {
    #[error("マスクの無いフレームをクライアントから受け取った")]
    UnmaskedFrame,
    #[error("マスクのあるフレームをサーバーから受け取った")]
    MaskedFrame,
    #[error("予約ビットが立っている")]
    ReservedBits,
    #[error("定義されていないオペコード: {0:#x}")]
    UnknownOpcode(u8),
    #[error("制御フレームが分割されている")]
    FragmentedControl,
    #[error("制御フレームが 125 バイトを超えている")]
    ControlTooLong,
    #[error("長さが最短の形で書かれていない")]
    NonMinimalLength,
    #[error("64 ビットの長さの最上位ビットが立っている")]
    LengthOverflow,
    #[error("メッセージの途中ではないのに、続きのフレームを受け取った")]
    UnexpectedContinuation,
    #[error("分割されたメッセージの途中で、別のメッセージが始まった")]
    ExpectedContinuation,
    #[error("正しい UTF-8 ではない")]
    InvalidUtf8,
    #[error("close フレームのペイロードが 1 バイトしかない")]
    ClosePayloadLength,
    #[error("使えない close の符号: {0}")]
    CloseCode(u16),
    #[error("メッセージが大きすぎる")]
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
#[error("制御フレームのペイロードは 125 バイトまで")]
pub struct ControlTooLong;
