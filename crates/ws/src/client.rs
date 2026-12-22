use crate::close::CloseCode;
use crate::encode::{FrameHeader, OpCode, write_close, write_control};
use crate::error::ControlTooLong;
use crate::mask::MaskKey;

pub fn encode_text(out: &mut Vec<u8>, text: &str, key: MaskKey) {
    write_data(out, OpCode::Text, text.as_bytes(), key);
}

pub fn encode_binary(out: &mut Vec<u8>, data: &[u8], key: MaskKey) {
    write_data(out, OpCode::Binary, data, key);
}

pub fn encode_ping(out: &mut Vec<u8>, payload: &[u8], key: MaskKey) -> Result<(), ControlTooLong> {
    write_control(out, OpCode::Ping, Some(key), payload)
}

pub fn encode_pong(out: &mut Vec<u8>, payload: &[u8], key: MaskKey) -> Result<(), ControlTooLong> {
    write_control(out, OpCode::Pong, Some(key), payload)
}

pub fn encode_close(out: &mut Vec<u8>, close: Option<(CloseCode, &str)>, key: MaskKey) {
    write_close(out, Some(key), close);
}

fn write_data(out: &mut Vec<u8>, opcode: OpCode, payload: &[u8], key: MaskKey) {
    FrameHeader {
        mask: Some(key),
        ..FrameHeader::new(opcode)
    }
    .write_frame(out, payload);
}
