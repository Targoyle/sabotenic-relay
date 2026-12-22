use crate::close::{self, Close};
use crate::encode::{MAX_CONTROL_PAYLOAD, MAX_HEADER, OpCode};
use crate::error::ProtocolError;
use crate::mask::{MaskKey, apply_mask};

const FIRST_ALLOCATION: usize = 4096;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Role {
    #[default]
    Server,
    Client,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecoderConfig {
    pub role: Role,
    pub max_message_bytes: usize,
    pub accept_rsv1: bool,
}

impl Default for DecoderConfig {
    fn default() -> Self {
        Self {
            role: Role::Server,
            max_message_bytes: 128 * 1024,
            accept_rsv1: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Message<'a> {
    Text(&'a str),
    Binary(&'a [u8]),
    Compressed { text: bool, data: &'a [u8] },
    Ping(&'a [u8]),
    Pong(&'a [u8]),
    Close(Option<Close<'a>>),
}

#[derive(Debug)]
pub struct Decoder {
    message_then_control: Vec<u8>,
    message_len: usize,
    delivered_text: String,
    message: Option<DataKind>,
    finished_messages: u32,
    phase: Phase,
    partial_header: [u8; MAX_HEADER],
    partial_header_len: u8,
    release_on_next_call: bool,
    max_message_bytes: usize,
    role: Role,
    accept_rsv1: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DataKind {
    text: bool,
    compressed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FrameKind {
    Data(DataKind),
    Ping,
    Pong,
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Frame {
    kind: FrameKind,
    fin: bool,
    mask_for_next_byte: MaskKey,
    remaining: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Header,
    Payload(Frame),
    Closed,
    Failed(ProtocolError),
}

enum Payload<'i> {
    InInput(&'i mut [u8]),
    InBuffer { start: usize },
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new(DecoderConfig::default())
    }
}

impl Decoder {
    pub const fn new(config: DecoderConfig) -> Self {
        Self {
            message_then_control: Vec::new(),
            message_len: 0,
            delivered_text: String::new(),
            message: None,
            finished_messages: 0,
            phase: Phase::Header,
            partial_header: [0; MAX_HEADER],
            partial_header_len: 0,
            release_on_next_call: false,
            max_message_bytes: config.max_message_bytes,
            role: config.role,
            accept_rsv1: config.accept_rsv1,
        }
    }

    pub fn decode<'d, 'i: 'd>(
        &'d mut self,
        input: &mut &'i mut [u8],
    ) -> Result<Option<Message<'d>>, ProtocolError> {
        self.release_delivered();
        match self.phase {
            Phase::Header | Phase::Payload(_) => {}
            Phase::Closed => {
                *input = &mut [];
                return Ok(None);
            }
            Phase::Failed(error) => {
                *input = &mut [];
                return Err(error);
            }
        }

        let (kind, payload) = match self.advance(input) {
            Ok(Some(ready)) => ready,
            Ok(None) => return Ok(None),
            Err(error) => {
                *input = &mut [];
                return Err(self.fail(error));
            }
        };
        self.release_on_next_call = true;
        if self.message.is_none() {
            self.finished_messages = self.finished_messages.wrapping_add(1);
        }
        let message = self.deliver(kind, payload);
        if matches!(message, Err(_) | Ok(Message::Close(_))) {
            *input = &mut [];
        }
        message.map(Some)
    }

    pub fn is_idle(&self) -> bool {
        self.phase == Phase::Header && self.partial_header_len == 0 && self.message.is_none()
    }

    pub fn unfinished_message(&self) -> Option<u32> {
        (!self.is_idle()).then_some(self.finished_messages)
    }

    pub fn heap_bytes(&self) -> usize {
        self.message_then_control
            .capacity()
            .saturating_add(self.delivered_text.capacity())
    }

    fn deliver<'d>(
        &'d mut self,
        kind: FrameKind,
        payload: Payload<'d>,
    ) -> Result<Message<'d>, ProtocolError> {
        match kind {
            FrameKind::Data(DataKind {
                text,
                compressed: true,
            }) => Ok(Message::Compressed {
                text,
                data: self.resolve(payload),
            }),
            FrameKind::Data(DataKind { text: true, .. }) => self.deliver_text(payload),
            FrameKind::Data(DataKind { text: false, .. }) => {
                Ok(Message::Binary(self.resolve(payload)))
            }
            FrameKind::Ping => Ok(Message::Ping(self.resolve(payload))),
            FrameKind::Pong => Ok(Message::Pong(self.resolve(payload))),
            FrameKind::Close => self.deliver_close(payload),
        }
    }

    fn resolve<'d>(&'d self, payload: Payload<'d>) -> &'d [u8] {
        match payload {
            Payload::InInput(payload) => payload,
            Payload::InBuffer { start } => {
                self.message_then_control.get(start..).unwrap_or_default()
            }
        }
    }

    fn deliver_text<'d>(&'d mut self, payload: Payload<'d>) -> Result<Message<'d>, ProtocolError> {
        match payload {
            Payload::InInput(payload) => match std::str::from_utf8(payload) {
                Ok(text) => Ok(Message::Text(text)),
                Err(_) => Err(self.fail(ProtocolError::InvalidUtf8)),
            },
            Payload::InBuffer { .. } => {
                match String::from_utf8(std::mem::take(&mut self.message_then_control)) {
                    Ok(text) => {
                        self.delivered_text = text;
                        Ok(Message::Text(&self.delivered_text))
                    }
                    Err(_) => Err(self.fail(ProtocolError::InvalidUtf8)),
                }
            }
        }
    }

    fn deliver_close<'d>(&'d mut self, payload: Payload<'d>) -> Result<Message<'d>, ProtocolError> {
        let payload = match payload {
            Payload::InInput(payload) => {
                self.enter_final_phase(Phase::Closed);
                return match close::parse(payload) {
                    Ok(close) => Ok(Message::Close(close)),
                    Err(error) => Err(self.fail(error)),
                };
            }
            Payload::InBuffer { start } => self.message_then_control.split_off(start),
        };
        self.enter_final_phase(Phase::Closed);
        if let Err(error) = close::parse(&payload) {
            return Err(self.fail(error));
        }
        self.message_then_control = payload;
        close::parse(&self.message_then_control).map(Message::Close)
    }

    fn fail(&mut self, error: ProtocolError) -> ProtocolError {
        self.enter_final_phase(Phase::Failed(error));
        error
    }

    fn enter_final_phase(&mut self, phase: Phase) {
        self.phase = phase;
        self.message = None;
        self.message_len = 0;
        self.message_then_control = Vec::new();
    }

    fn release_delivered(&mut self) {
        if !self.release_on_next_call {
            return;
        }
        self.release_on_next_call = false;
        self.delivered_text = String::new();
        if self.message.is_some() {
            self.message_then_control.truncate(self.message_len);
        } else {
            self.message_then_control = Vec::new();
            self.message_len = 0;
        }
    }

    fn advance<'i>(
        &mut self,
        input: &mut &'i mut [u8],
    ) -> Result<Option<(FrameKind, Payload<'i>)>, ProtocolError> {
        loop {
            let mut frame = match self.phase {
                Phase::Payload(frame) => frame,
                _ => match self.read_header(input)? {
                    Some(frame) => frame,
                    None => return Ok(None),
                },
            };
            let start = match frame.kind {
                FrameKind::Data(kind) => {
                    self.message = Some(kind);
                    0
                }
                _ => self.message_len,
            };

            let chunk = take_front(input, frame.remaining);
            apply_mask(chunk, frame.mask_for_next_byte);
            frame.mask_for_next_byte.rotate_left(chunk.len() % 4);
            frame.remaining -= chunk.len();

            if frame.remaining > 0 {
                self.store(chunk, &frame);
                self.phase = Phase::Payload(frame);
                return Ok(None);
            }
            self.phase = Phase::Header;
            if !frame.fin {
                self.store(chunk, &frame);
                continue;
            }
            if matches!(frame.kind, FrameKind::Data(_)) {
                self.message = None;
            }
            if self.message_then_control.len() == start {
                return Ok(Some((frame.kind, Payload::InInput(chunk))));
            }
            self.store(chunk, &frame);
            return Ok(Some((frame.kind, Payload::InBuffer { start })));
        }
    }

    fn read_header(&mut self, input: &mut &mut [u8]) -> Result<Option<Frame>, ProtocolError> {
        if self.partial_header_len == 0
            && let Some((frame, header_len)) = self.parse_header(input)?
        {
            take_front(input, header_len);
            return Ok(Some(frame));
        }
        while let [byte] = *take_front(input, 1) {
            if let Some(slot) = self
                .partial_header
                .get_mut(usize::from(self.partial_header_len))
            {
                *slot = byte;
                self.partial_header_len += 1;
            }
            let arrived = self
                .partial_header
                .get(..usize::from(self.partial_header_len))
                .unwrap_or_default();
            if let Some((frame, _)) = self.parse_header(arrived)? {
                self.partial_header_len = 0;
                return Ok(Some(frame));
            }
        }
        Ok(None)
    }

    fn parse_header(&self, bytes: &[u8]) -> Result<Option<(Frame, usize)>, ProtocolError> {
        let Some((&first, bytes)) = bytes.split_first() else {
            return Ok(None);
        };
        let kind = self.parse_first_byte(first)?;
        let fin = first & 0x80 != 0;
        let is_data = matches!(kind, FrameKind::Data(_));

        let Some((&second, bytes)) = bytes.split_first() else {
            return Ok(None);
        };
        match (self.role, second & 0x80 != 0) {
            (Role::Server, false) => return Err(ProtocolError::UnmaskedFrame),
            (Role::Client, true) => return Err(ProtocolError::MaskedFrame),
            _ => {}
        }
        let short_len = second & 0x7f;
        if !is_data && usize::from(short_len) > MAX_CONTROL_PAYLOAD {
            return Err(ProtocolError::ControlTooLong);
        }
        let (payload_len, bytes, extended_len_size) = match short_len {
            126 => {
                let Some((len, bytes)) = bytes.split_first_chunk::<2>() else {
                    return Ok(None);
                };
                let len = u16::from_be_bytes(*len);
                if len < 126 {
                    return Err(ProtocolError::NonMinimalLength);
                }
                (u64::from(len), bytes, 2)
            }
            127 => {
                let Some((len, bytes)) = bytes.split_first_chunk::<8>() else {
                    return Ok(None);
                };
                let len = u64::from_be_bytes(*len);
                if len >> 63 != 0 {
                    return Err(ProtocolError::LengthOverflow);
                }
                if len <= u64::from(u16::MAX) {
                    return Err(ProtocolError::NonMinimalLength);
                }
                (len, bytes, 8)
            }
            len => (u64::from(len), bytes, 0),
        };
        let payload_len =
            usize::try_from(payload_len).map_err(|_| ProtocolError::MessageTooLarge)?;
        if is_data && payload_len > self.max_message_bytes.saturating_sub(self.message_len) {
            return Err(ProtocolError::MessageTooLarge);
        }

        let (mask, mask_size) = match self.role {
            Role::Client => ([0; 4], 0),
            Role::Server => match bytes.first_chunk::<4>() {
                Some(mask) => (*mask, 4),
                None => return Ok(None),
            },
        };
        let frame = Frame {
            kind,
            fin,
            mask_for_next_byte: mask,
            remaining: payload_len,
        };
        Ok(Some((frame, 2 + extended_len_size + mask_size)))
    }

    fn parse_first_byte(&self, first: u8) -> Result<FrameKind, ProtocolError> {
        let fin = first & 0x80 != 0;
        let rsv1 = first & 0x40 != 0;
        let rsv2_or_rsv3 = first & 0x30 != 0;
        if rsv2_or_rsv3 || (rsv1 && !self.accept_rsv1) {
            return Err(ProtocolError::ReservedBits);
        }
        let opcode =
            OpCode::from_u8(first & 0x0f).ok_or(ProtocolError::UnknownOpcode(first & 0x0f))?;
        if opcode.is_control() && !fin {
            return Err(ProtocolError::FragmentedControl);
        }
        let kind = match (opcode, self.message) {
            (OpCode::Close, _) => FrameKind::Close,
            (OpCode::Ping, _) => FrameKind::Ping,
            (OpCode::Pong, _) => FrameKind::Pong,
            (OpCode::Continuation, Some(kind)) => FrameKind::Data(kind),
            (OpCode::Continuation, None) => return Err(ProtocolError::UnexpectedContinuation),
            (OpCode::Text | OpCode::Binary, Some(_)) => {
                return Err(ProtocolError::ExpectedContinuation);
            }
            (OpCode::Text | OpCode::Binary, None) => FrameKind::Data(DataKind {
                text: opcode == OpCode::Text,
                compressed: rsv1,
            }),
        };
        if rsv1 && !matches!(opcode, OpCode::Text | OpCode::Binary) {
            return Err(ProtocolError::ReservedBits);
        }
        Ok(kind)
    }

    fn store(&mut self, chunk: &[u8], frame: &Frame) {
        if chunk.is_empty() {
            return;
        }
        let len = self.message_then_control.len();
        let capacity = self.message_then_control.capacity();
        let needed = len.saturating_add(chunk.len());
        if needed > capacity {
            let most_that_can_arrive = if frame.fin {
                needed.saturating_add(frame.remaining)
            } else {
                self.max_message_bytes
            };
            let target = capacity
                .saturating_mul(2)
                .max(FIRST_ALLOCATION)
                .min(most_that_can_arrive)
                .max(needed);
            self.message_then_control.reserve_exact(target - len);
        }
        self.message_then_control.extend_from_slice(chunk);
        if matches!(frame.kind, FrameKind::Data(_)) {
            self.message_len = self.message_then_control.len();
        }
    }
}

fn take_front<'i>(input: &mut &'i mut [u8], len: usize) -> &'i mut [u8] {
    let len = len.min(input.len());
    let (front, rest) = std::mem::take(input).split_at_mut(len);
    *input = rest;
    front
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoder_struct_stays_within_104_bytes() {
        assert!(size_of::<Decoder>() <= 104, "{}", size_of::<Decoder>());
    }
}
