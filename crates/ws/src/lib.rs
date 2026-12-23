#![forbid(unsafe_code)]

pub mod client;
mod close;
mod decode;
pub mod deflate;
mod encode;
mod error;
mod mask;
mod request;
mod response;
mod syntax;

pub use close::{Close, CloseCode};
pub use decode::{Decoder, DecoderConfig, Message, Role};
pub use encode::{
    FrameHeader, HeaderBytes, MAX_CLOSE_REASON, MAX_CONTROL_PAYLOAD, OpCode, encode_binary,
    encode_close, encode_header, encode_ping, encode_pong, encode_text,
};
pub use error::{ControlTooLong, ProtocolError};
pub use mask::{MaskKey, apply_mask};
pub use request::{
    BodyLengthError, DEFAULT_MAX_HEAD_BYTES, MAX_HEADERS, Request, RequestError, SingleHeader,
    Upgrade, UpgradeError, accept_key, parse_request,
};
pub use response::{ResponseError, write_response, write_response_head};
