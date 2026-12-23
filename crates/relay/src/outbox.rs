use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::IoSlice;

use bytes::{Buf, Bytes, BytesMut};
use sabotenic_proto::RelayMessage;
use sabotenic_ws::{OpCode, encode_header};

use crate::memory::{MemoryShare, MemoryTotal};

const TAIL_BLOCK_BYTES: usize = 1024;
const MAX_IDLE_SEGMENTS: usize = 16;

thread_local! {
    static SCRATCH: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Kind {
    #[default]
    Reply,
    DeliveryHeader,
    SharedBody,
    QueryResult,
}

#[derive(Debug)]
struct Segment {
    bytes: Bytes,
    kind: Kind,
    own_memory: usize,
}

#[derive(Debug, Default)]
struct Waiting {
    replies: usize,
    delivery_headers: usize,
    shared_bodies: usize,
    query_results: usize,
}

impl Waiting {
    fn of(&mut self, kind: Kind) -> &mut usize {
        match kind {
            Kind::Reply => &mut self.replies,
            Kind::DeliveryHeader => &mut self.delivery_headers,
            Kind::SharedBody => &mut self.shared_bodies,
            Kind::QueryResult => &mut self.query_results,
        }
    }
}

#[derive(Debug)]
pub struct Outbox {
    segments: VecDeque<Segment>,
    tail: BytesMut,
    tail_kind: Kind,
    waiting: Waiting,
    segments_own_memory: usize,
    left_by_last_write: usize,
    memory_left_by_last_write: usize,
    memory: MemoryShare,
}

impl Outbox {
    pub fn new(send_memory: &MemoryTotal) -> Self {
        Self {
            segments: VecDeque::new(),
            tail: BytesMut::new(),
            tail_kind: Kind::default(),
            waiting: Waiting::default(),
            segments_own_memory: 0,
            left_by_last_write: 0,
            memory_left_by_last_write: 0,
            memory: send_memory.share(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn len(&self) -> usize {
        self.reply_bytes() + self.delivery_bytes() + self.waiting.query_results
    }

    pub fn reply_bytes(&self) -> usize {
        self.waiting.replies
    }

    pub fn delivery_bytes(&self) -> usize {
        self.waiting.delivery_headers + self.waiting.shared_bodies
    }

    pub fn left_by_last_write(&self) -> usize {
        self.left_by_last_write
    }

    pub fn memory_left_by_last_write(&self) -> usize {
        self.memory_left_by_last_write
    }

    pub fn pushed_since_last_write(&self) -> usize {
        self.len().saturating_sub(self.left_by_last_write)
    }

    pub fn push_frame(&mut self, write_frame: impl FnOnce(&mut Vec<u8>)) {
        SCRATCH.with_borrow_mut(|scratch| {
            scratch.clear();
            write_frame(scratch);
            self.push_own(Kind::Reply, &[scratch]);
        });
    }

    pub fn push_text(&mut self, write_text: impl FnOnce(&mut Vec<u8>)) {
        SCRATCH.with_borrow_mut(|scratch| {
            scratch.clear();
            write_text(scratch);
            let header = encode_header(OpCode::Text, scratch.len(), true);
            self.push_own(Kind::Reply, &[&header, scratch]);
        });
    }

    pub fn push_message(&mut self, message: RelayMessage<'_>) {
        self.push_text(|out| message.write_to(out));
    }

    pub fn push_shared_text(&mut self, prefix: &[u8], shared: &Bytes) {
        let header = encode_header(OpCode::Text, prefix.len() + shared.len(), true);
        self.push_own(Kind::DeliveryHeader, &[&header, prefix]);
        self.push_segment(Kind::SharedBody, shared.clone());
    }

    pub fn push_query_frames(&mut self, frames: Bytes) {
        self.push_segment(Kind::QueryResult, frames);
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
                *self.waiting.of(self.tail_kind) -= taken;
                break;
            };
            let taken = written.min(front.bytes.len());
            front.bytes.advance(taken);
            written -= taken;
            *self.waiting.of(front.kind) -= taken;
            if front.bytes.is_empty() {
                self.segments_own_memory -= front.own_memory;
                self.segments.pop_front();
            }
        }
        if self.is_empty() {
            self.release_memory();
        }
    }

    pub fn finish_write_attempt(&mut self) {
        let own_memory = self.segments_own_memory + self.tail.capacity();
        self.memory.set(own_memory);
        self.left_by_last_write = self.len();
        self.memory_left_by_last_write = own_memory + self.waiting.shared_bodies;
    }

    pub fn clear(&mut self) {
        self.segments = VecDeque::new();
        self.tail = BytesMut::new();
        self.waiting = Waiting::default();
        self.segments_own_memory = 0;
        self.finish_write_attempt();
    }

    fn push_own(&mut self, kind: Kind, parts: &[&[u8]]) {
        if self.tail_kind != kind {
            self.seal_tail();
            self.tail_kind = kind;
        }
        let added: usize = parts.iter().map(|part| part.len()).sum();
        if self.tail.capacity() - self.tail.len() < added {
            self.tail.reserve(added.max(TAIL_BLOCK_BYTES));
        }
        for part in parts {
            self.tail.extend_from_slice(part);
        }
        *self.waiting.of(kind) += added;
    }

    fn push_segment(&mut self, kind: Kind, bytes: Bytes) {
        if bytes.is_empty() {
            return;
        }
        self.seal_tail();
        *self.waiting.of(kind) += bytes.len();
        self.append(kind, bytes);
    }

    fn seal_tail(&mut self) {
        if !self.tail.is_empty() {
            let sealed = self.tail.split().freeze();
            self.append(self.tail_kind, sealed);
        }
    }

    fn append(&mut self, kind: Kind, bytes: Bytes) {
        let body = match kind {
            Kind::SharedBody => 0,
            Kind::Reply | Kind::DeliveryHeader | Kind::QueryResult => bytes.len(),
        };
        let own_memory = size_of::<Segment>() + body;
        self.segments_own_memory += own_memory;
        self.segments.push_back(Segment {
            bytes,
            kind,
            own_memory,
        });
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

    fn empty() -> Outbox {
        Outbox::new(&MemoryTotal::default())
    }

    fn contents(outbox: &Outbox) -> Vec<u8> {
        let mut slices = [IoSlice::new(&[]); 64];
        let filled = outbox.fill_slices(&mut slices);
        slices[..filled].iter().flat_map(|s| s.to_vec()).collect()
    }

    #[test]
    fn 積んだ順に並び_途中まで書いても続きから出る() {
        let mut outbox = empty();
        outbox.push_own_bytes(b"ab");
        outbox.push_query_frames(Bytes::from_static(b"cdef"));
        outbox.push_own_bytes(b"g");
        outbox.push_shared_text(b"[1,", &Bytes::from_static(b"2]"));
        outbox.push_own_bytes(b"hi");
        let all = b"abcdefg\x81\x05[1,2]hi";
        assert_eq!(contents(&outbox), all);
        assert_eq!(outbox.len(), all.len());

        for written in 1..=all.len() {
            outbox.advance(1);
            assert_eq!(contents(&outbox), &all[written..]);
            assert_eq!(outbox.len(), all.len() - written);
        }
        assert!(outbox.is_empty());
    }

    #[test]
    fn 応答と配信とクエリ結果を分けて集計する() {
        let mut outbox = empty();
        outbox.push_own_bytes(b"abc");
        outbox.push_shared_text(b"[1,", &Bytes::from_static(b"2]"));
        outbox.push_shared_text(b"[1,", &Bytes::from_static(b"3]"));
        outbox.push_own_bytes(b"de");
        outbox.push_query_frames(Bytes::from_static(b"0123456789"));
        let counts = |outbox: &Outbox| (outbox.reply_bytes(), outbox.delivery_bytes());
        assert_eq!(counts(&outbox), (5, 14));
        assert_eq!(outbox.len(), 29);
        outbox.advance(4);
        assert_eq!(counts(&outbox), (2, 13));
        outbox.advance(13);
        assert_eq!(counts(&outbox), (2, 0));
        outbox.advance(5);
        assert_eq!(counts(&outbox), (0, 0));
        assert_eq!(contents(&outbox), b"3456789");
        outbox.advance(7);
        assert!(outbox.is_empty());
    }

    #[test]
    fn 書き出しを試したあとに積んだ分を区別する() {
        let mut outbox = empty();
        outbox.push_own_bytes(b"abcde");
        assert_eq!(outbox.left_by_last_write(), 0);
        assert_eq!(outbox.pushed_since_last_write(), 5);
        outbox.advance(2);
        outbox.finish_write_attempt();
        assert_eq!(outbox.left_by_last_write(), 3);
        assert_eq!(outbox.pushed_since_last_write(), 0);
        outbox.push_own_bytes(b"fg");
        assert_eq!(outbox.pushed_since_last_write(), 2);
        outbox.clear();
        assert_eq!(outbox.left_by_last_write(), 0);
        assert_eq!(outbox.pushed_since_last_write(), 0);
    }

    #[test]
    fn 書き残したメモリを全体に数え_共有の本文は含めない() {
        let send_memory = MemoryTotal::default();
        let mut outbox = Outbox::new(&send_memory);
        outbox.push_shared_text(b"[", &Bytes::from(vec![b'x'; 1_000_000]));
        outbox.finish_write_attempt();
        let header_only = send_memory.used();
        assert!((1..4096).contains(&header_only), "{header_only}");
        assert!(outbox.memory_left_by_last_write() >= 1_000_000);

        outbox.push_query_frames(Bytes::from(vec![b'y'; 50_000]));
        outbox.finish_write_attempt();
        let with_results = send_memory.used();
        assert!(with_results >= header_only + 50_000, "{with_results}");

        outbox.advance(outbox.len() - 1);
        outbox.finish_write_attempt();
        assert!(send_memory.used() >= 50_000);
        assert!(outbox.memory_left_by_last_write() >= 50_000);
        outbox.advance(1);
        outbox.finish_write_attempt();
        assert_eq!(send_memory.used(), 0);
        assert_eq!(outbox.memory_left_by_last_write(), 0);

        outbox.push_own_bytes(b"abc");
        outbox.finish_write_attempt();
        assert!(send_memory.used() > 0);
        drop(outbox);
        assert_eq!(send_memory.used(), 0);
    }

    #[test]
    fn 空になったら確保したバッファ領域を解放する() {
        let mut outbox = empty();
        for _ in 0..1000 {
            outbox.push_shared_text(b"prefix", &Bytes::from_static(b"body"));
        }
        outbox.advance(outbox.len());
        assert!(outbox.is_empty());
        assert_eq!(outbox.tail.capacity(), 0);
        assert!(outbox.segments.capacity() <= MAX_IDLE_SEGMENTS);
    }

    #[test]
    fn 共有の本文はコピーしない() {
        let body = Bytes::from(vec![b'x'; 1000]);
        let mut outbox = empty();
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
        let mut outbox = empty();
        outbox.push_message(RelayMessage::Eose {
            subscription_id: "a",
            hints: &[],
        });
        assert_eq!(contents(&outbox), b"\x81\x0c[\"EOSE\",\"a\"]");
    }
}
