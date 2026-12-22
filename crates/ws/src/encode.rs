use crate::close::CloseCode;
use crate::error::ControlTooLong;
use crate::mask::{MaskKey, apply_mask};

pub const MAX_CONTROL_PAYLOAD: usize = 125;

pub const MAX_CLOSE_REASON: usize = MAX_CONTROL_PAYLOAD - 2;

pub(crate) const MAX_HEADER: usize = 14;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OpCode {
    Continuation,
    Text,
    Binary,
    Close,
    Ping,
    Pong,
}

impl OpCode {
    pub const fn as_u8(self) -> u8 {
        match self {
            Self::Continuation => 0x0,
            Self::Text => 0x1,
            Self::Binary => 0x2,
            Self::Close => 0x8,
            Self::Ping => 0x9,
            Self::Pong => 0xa,
        }
    }

    pub const fn from_u8(value: u8) -> Option<Self> {
        match value {
            0x0 => Some(Self::Continuation),
            0x1 => Some(Self::Text),
            0x2 => Some(Self::Binary),
            0x8 => Some(Self::Close),
            0x9 => Some(Self::Ping),
            0xa => Some(Self::Pong),
            _ => None,
        }
    }

    pub const fn is_control(self) -> bool {
        matches!(self, Self::Close | Self::Ping | Self::Pong)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameHeader {
    pub opcode: OpCode,
    pub fin: bool,
    pub rsv1: bool,
    pub mask: Option<MaskKey>,
}

impl FrameHeader {
    pub const fn new(opcode: OpCode) -> Self {
        Self {
            opcode,
            fin: true,
            rsv1: false,
            mask: None,
        }
    }

    pub fn encode(self, payload_len: usize) -> HeaderBytes {
        let mut out = HeaderBytes {
            bytes: [0; MAX_HEADER],
            len: 0,
        };
        out.push([(u8::from(self.fin) << 7) | (u8::from(self.rsv1) << 6) | self.opcode.as_u8()]);
        let mask_bit = u8::from(self.mask.is_some()) << 7;
        if payload_len <= MAX_CONTROL_PAYLOAD {
            out.push([mask_bit | payload_len as u8]);
        } else if let Ok(len) = u16::try_from(payload_len) {
            out.push([mask_bit | 126]);
            out.push(len.to_be_bytes());
        } else {
            out.push([mask_bit | 127]);
            out.push((payload_len as u64).to_be_bytes());
        }
        if let Some(key) = self.mask {
            out.push(key);
        }
        out
    }

    pub fn write_frame(self, out: &mut Vec<u8>, payload: &[u8]) {
        let header = self.encode(payload.len());
        out.reserve(header.len().saturating_add(payload.len()));
        out.extend_from_slice(&header);
        let start = out.len();
        out.extend_from_slice(payload);
        if let (Some(key), Some(written)) = (self.mask, out.get_mut(start..)) {
            apply_mask(written, key);
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct HeaderBytes {
    bytes: [u8; MAX_HEADER],
    len: u8,
}

impl HeaderBytes {
    fn push<const N: usize>(&mut self, part: [u8; N]) {
        let room = self.bytes.get_mut(usize::from(self.len)..);
        if let Some(room) = room.and_then(|room| room.first_chunk_mut::<N>()) {
            *room = part;
            self.len += N as u8;
        }
    }
}

impl std::ops::Deref for HeaderBytes {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        self.bytes.get(..usize::from(self.len)).unwrap_or_default()
    }
}

impl AsRef<[u8]> for HeaderBytes {
    fn as_ref(&self) -> &[u8] {
        self
    }
}

pub fn encode_header(opcode: OpCode, payload_len: usize, fin: bool) -> HeaderBytes {
    FrameHeader {
        fin,
        ..FrameHeader::new(opcode)
    }
    .encode(payload_len)
}

pub fn encode_text(out: &mut Vec<u8>, text: &str) {
    FrameHeader::new(OpCode::Text).write_frame(out, text.as_bytes());
}

pub fn encode_binary(out: &mut Vec<u8>, data: &[u8]) {
    FrameHeader::new(OpCode::Binary).write_frame(out, data);
}

pub fn encode_ping(out: &mut Vec<u8>, payload: &[u8]) -> Result<(), ControlTooLong> {
    write_control(out, OpCode::Ping, None, payload)
}

pub fn encode_pong(out: &mut Vec<u8>, payload: &[u8]) -> Result<(), ControlTooLong> {
    write_control(out, OpCode::Pong, None, payload)
}

pub fn encode_close(out: &mut Vec<u8>, close: Option<(CloseCode, &str)>) {
    write_close(out, None, close);
}

pub(crate) fn write_control(
    out: &mut Vec<u8>,
    opcode: OpCode,
    mask: Option<MaskKey>,
    payload: &[u8],
) -> Result<(), ControlTooLong> {
    if payload.len() > MAX_CONTROL_PAYLOAD {
        return Err(ControlTooLong);
    }
    FrameHeader {
        mask,
        ..FrameHeader::new(opcode)
    }
    .write_frame(out, payload);
    Ok(())
}

pub(crate) fn write_close(
    out: &mut Vec<u8>,
    mask: Option<MaskKey>,
    close: Option<(CloseCode, &str)>,
) {
    let mut payload = [0; MAX_CONTROL_PAYLOAD];
    let mut len = 0;
    if let Some((code, reason)) = close {
        let end = reason.floor_char_boundary(MAX_CLOSE_REASON);
        let reason = reason.as_bytes().get(..end).unwrap_or_default();
        let code = code.as_u16().to_be_bytes();
        for (slot, byte) in payload.iter_mut().zip(code.iter().chain(reason)) {
            *slot = *byte;
            len += 1;
        }
    }
    FrameHeader {
        mask,
        ..FrameHeader::new(OpCode::Close)
    }
    .write_frame(out, payload.get(..len).unwrap_or_default());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_length_boundaries() {
        assert_eq!(&*encode_header(OpCode::Text, 0, true), [0x81, 0]);
        assert_eq!(&*encode_header(OpCode::Binary, 125, true), [0x82, 125]);
        assert_eq!(&*encode_header(OpCode::Text, 126, false), [1, 126, 0, 126]);
        assert_eq!(
            &*encode_header(OpCode::Continuation, 65535, true),
            [0x80, 126, 0xff, 0xff]
        );
        assert_eq!(
            &*encode_header(OpCode::Text, 65536, true),
            [0x81, 127, 0, 0, 0, 0, 0, 1, 0, 0]
        );
        let masked = FrameHeader {
            mask: Some([1, 2, 3, 4]),
            rsv1: true,
            ..FrameHeader::new(OpCode::Text)
        };
        assert_eq!(
            &*masked.encode(65536),
            [0xc1, 0xff, 0, 0, 0, 0, 0, 1, 0, 0, 1, 2, 3, 4]
        );
    }

    #[test]
    fn control_payload_is_limited() {
        let mut out = vec![9];
        assert_eq!(encode_ping(&mut out, &[0; 126]), Err(ControlTooLong));
        assert_eq!(encode_pong(&mut out, &[0; 126]), Err(ControlTooLong));
        assert_eq!(out, [9]);
        assert_eq!(encode_ping(&mut out, &[0; 125]), Ok(()));
        assert_eq!(out.len(), 1 + 2 + 125);
    }

    #[test]
    fn close_reason_is_cut_at_a_character_boundary() {
        let mut out = Vec::new();
        encode_close(&mut out, None);
        assert_eq!(out, [0x88, 0]);

        out.clear();
        encode_close(&mut out, Some((CloseCode::NORMAL, "bye")));
        assert_eq!(out, [0x88, 5, 0x03, 0xe8, b'b', b'y', b'e']);

        out.clear();
        encode_close(&mut out, Some((CloseCode::NORMAL, &"あ".repeat(50))));
        assert_eq!(out[1], 125);
        out.clear();
        let reason = format!("a{}", "あ".repeat(50));
        encode_close(&mut out, Some((CloseCode::NORMAL, &reason)));
        assert_eq!(out[1], 2 + 1 + 40 * 3);
        assert!(std::str::from_utf8(&out[4..]).is_ok());
    }
}
