use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::IoSlice;

use bytes::{Buf, Bytes, BytesMut};
use sabotenic_proto::RelayMessage;
use sabotenic_ws::{OpCode, encode_header};

const TAIL_BLOCK_BYTES: usize = 1024;
const MAX_IDLE_SEGMENTS: usize = 16;

thread_local! {
    static SCRATCH: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

#[derive(Debug)]
struct Segment {
    bytes: Bytes,
    from_query: bool,
}

#[derive(Debug, Default)]
pub struct Outbox {
    segments: VecDeque<Segment>,
    tail: BytesMut,
    live_bytes: usize,
    query_bytes: usize,
}

impl Outbox {
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn len(&self) -> usize {
        self.live_bytes + self.query_bytes
    }

    pub fn live_bytes(&self) -> usize {
        self.live_bytes
    }

    pub fn push_frame(&mut self, write_frame: impl FnOnce(&mut Vec<u8>)) {
        SCRATCH.with_borrow_mut(|scratch| {
            scratch.clear();
            write_frame(scratch);
            self.push_own(&[scratch]);
        });
    }

    pub fn push_text(&mut self, write_text: impl FnOnce(&mut Vec<u8>)) {
        SCRATCH.with_borrow_mut(|scratch| {
            scratch.clear();
            write_text(scratch);
            let header = encode_header(OpCode::Text, scratch.len(), true);
            self.push_own(&[&header, scratch]);
        });
    }

    pub fn push_message(&mut self, message: RelayMessage<'_>) {
        self.push_text(|out| message.write_to(out));
    }

    pub fn push_shared_text(&mut self, prefix: &[u8], shared: &Bytes) {
        let header = encode_header(OpCode::Text, prefix.len() + shared.len(), true);
        self.push_own(&[&header, prefix]);
        self.push_segment(shared.clone(), false);
    }

    pub fn push_query_frames(&mut self, frames: Bytes) {
        self.push_segment(frames, true);
    }

    pub fn fill_slices<'a>(&'a self, slices: &mut [IoSlice<'a>]) -> usize {
        let parts = self
            .segments
            .iter()
            .map(|segment| segment.bytes.as_ref())
            .chain((!self.tail.is_empty()).then_some(self.tail.as_ref()));
        let mut filled = 0;
        for (slice, part) in slices.iter_mut().zip(parts) {
            *slice = IoSlice::new(part);
            filled += 1;
        }
        filled
    }

    pub fn advance(&mut self, mut written: usize) {
        while written > 0 {
            let Some(front) = self.segments.front_mut() else {
                let taken = written.min(self.tail.len());
                self.tail.advance(taken);
                self.live_bytes -= taken;
                break;
            };
            let taken = written.min(front.bytes.len());
            front.bytes.advance(taken);
            written -= taken;
            if front.from_query {
                self.query_bytes -= taken;
            } else {
                self.live_bytes -= taken;
            }
            if front.bytes.is_empty() {
                self.segments.pop_front();
            }
        }
        if self.is_empty() {
            self.release_memory();
        }
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    fn push_own(&mut self, parts: &[&[u8]]) {
        let added: usize = parts.iter().map(|part| part.len()).sum();
        if self.tail.capacity() - self.tail.len() < added {
            self.tail.reserve(added.max(TAIL_BLOCK_BYTES));
        }
        for part in parts {
            self.tail.extend_from_slice(part);
        }
        self.live_bytes += added;
    }

    fn push_segment(&mut self, bytes: Bytes, from_query: bool) {
        if bytes.is_empty() {
            return;
        }
        if !self.tail.is_empty() {
            self.segments.push_back(Segment {
                bytes: self.tail.split().freeze(),
                from_query: false,
            });
        }
        if from_query {
            self.query_bytes += bytes.len();
        } else {
            self.live_bytes += bytes.len();
        }
        self.segments.push_back(Segment { bytes, from_query });
    }

    fn release_memory(&mut self) {
        self.tail = BytesMut::new();
        if self.segments.capacity() > MAX_IDLE_SEGMENTS {
            self.segments = VecDeque::new();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Outbox {
        fn push_own_bytes(&mut self, bytes: &[u8]) {
            self.push_frame(|out| out.extend_from_slice(bytes));
        }
    }

    fn contents(outbox: &Outbox) -> Vec<u8> {
        let mut slices = [IoSlice::new(&[]); 64];
        let filled = outbox.fill_slices(&mut slices);
        slices[..filled].iter().flat_map(|s| s.to_vec()).collect()
    }

    #[test]
    fn 積んだ順に並び_途中まで書いても続きから出る() {
        let mut outbox = Outbox::default();
        outbox.push_own_bytes(b"ab");
        outbox.push_query_frames(Bytes::from_static(b"cdef"));
        outbox.push_own_bytes(b"g");
        outbox.push_shared_text(b"[1,", &Bytes::from_static(b"2]"));
        outbox.push_own_bytes(b"hi");
        let all = b"abcdefg\x81\x05[1,2]hi";
        assert_eq!(contents(&outbox), all);
        assert_eq!(outbox.len(), all.len());
        assert_eq!(outbox.live_bytes(), all.len() - 4);

        for written in 1..=all.len() {
            outbox.advance(1);
            assert_eq!(contents(&outbox), &all[written..]);
            assert_eq!(outbox.len(), all.len() - written);
        }
        assert!(outbox.is_empty());
        assert_eq!(outbox.live_bytes(), 0);
    }

    #[test]
    fn まとめて進めても残りの数え方が合う() {
        let mut outbox = Outbox::default();
        outbox.push_query_frames(Bytes::from_static(b"0123456789"));
        outbox.push_own_bytes(b"abc");
        outbox.advance(12);
        assert_eq!(contents(&outbox), b"c");
        assert_eq!((outbox.len(), outbox.live_bytes()), (1, 1));
        outbox.advance(1);
        assert!(outbox.is_empty());
    }

    #[test]
    fn 空になったら場所を返す() {
        let mut outbox = Outbox::default();
        for _ in 0..1000 {
            outbox.push_shared_text(b"prefix", &Bytes::from_static(b"body"));
        }
        outbox.advance(outbox.len());
        assert!(outbox.is_empty());
        assert_eq!(outbox.tail.capacity(), 0);
        assert!(outbox.segments.capacity() <= MAX_IDLE_SEGMENTS);
    }

    #[test]
    fn 共有の本文は写さない() {
        let body = Bytes::from(vec![b'x'; 1000]);
        let mut outbox = Outbox::default();
        outbox.push_shared_text(b"[", &body);
        assert!(
            outbox
                .segments
                .iter()
                .any(|s| std::ptr::eq(s.bytes.as_ptr(), body.as_ptr()))
        );
    }

    #[test]
    fn リレーのメッセージを_1_フレームにする() {
        let mut outbox = Outbox::default();
        outbox.push_message(RelayMessage::Eose {
            subscription_id: "a",
        });
        assert_eq!(contents(&outbox), b"\x81\x0c[\"EOSE\",\"a\"]");
    }
}
