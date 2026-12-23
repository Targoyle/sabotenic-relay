use std::ops::ControlFlow;

use crate::{
    ID_LEN, PROTOCOL_VERSION,
    error::FrameLimitError,
    fingerprint::FINGERPRINT_LEN,
    items::ItemSet,
    point::Point,
    varint::{VARINT_MAX_LEN, varint},
};

pub(crate) const MODE_SKIP: u64 = 0;
pub(crate) const MODE_FINGERPRINT: u64 = 1;
pub(crate) const MODE_ID_LIST: u64 = 2;

pub(crate) const BUCKETS: usize = 16;
pub(crate) const MAX_LISTED_ITEMS: usize = 2 * BUCKETS - 1;

const VERSION_LEN: usize = 1;
const MODE_LEN: usize = 1;
const SKIP_MAX_LEN: usize = VARINT_MAX_LEN + 1 + ID_LEN + MODE_LEN;
const FINGERPRINT_MAX_LEN: usize = SKIP_MAX_LEN + FINGERPRINT_LEN;
const ID_LIST_HEADER_MAX_LEN: usize = SKIP_MAX_LEN + VARINT_MAX_LEN;
const CLOSING_MAX_LEN: usize = 2 + MODE_LEN + FINGERPRINT_LEN;
const RESERVED_LEN: usize = SKIP_MAX_LEN + CLOSING_MAX_LEN;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameLimit(usize);

impl FrameLimit {
    pub const MIN: usize =
        VERSION_LEN + SKIP_MAX_LEN + ID_LIST_HEADER_MAX_LEN + ID_LEN + RESERVED_LEN;

    pub fn new(bytes: usize) -> Result<Self, FrameLimitError> {
        if bytes < Self::MIN {
            return Err(FrameLimitError {
                given: bytes,
                min: Self::MIN,
            });
        }
        Ok(Self(bytes))
    }

    pub fn bytes(self) -> usize {
        self.0
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Edge {
    pub index: usize,
    pub bound: Point,
}

pub(crate) struct FrameWriter<'a> {
    items: &'a ItemSet,
    payload_end: usize,
    bytes: Vec<u8>,
    last_timestamp: u64,
    written: Edge,
    processed: Edge,
}

impl<'a> FrameWriter<'a> {
    pub fn new(items: &'a ItemSet, limit: FrameLimit) -> Self {
        let start = Edge {
            index: 0,
            bound: Point::START,
        };
        Self {
            items,
            payload_end: limit.bytes().saturating_sub(RESERVED_LEN),
            bytes: vec![PROTOCOL_VERSION],
            last_timestamp: 0,
            written: start,
            processed: start,
        }
    }

    pub fn processed_items(&self) -> usize {
        self.processed.index
    }

    pub fn skip_to(&mut self, end: Edge) {
        self.processed = end;
    }

    pub fn split_to(&mut self, end: Edge) -> ControlFlow<()> {
        let start = self.processed.index;
        let count = end.index.saturating_sub(start);
        if count <= MAX_LISTED_ITEMS {
            return self.list_to(end);
        }
        for bucket in 1..BUCKETS {
            let index = start + count * bucket / BUCKETS;
            let bound = self.items.bound_before(index);
            self.fingerprint_to(Edge { index, bound })?;
        }
        self.fingerprint_to(end)
    }

    pub fn list_to(&mut self, end: Edge) -> ControlFlow<()> {
        self.write_pending_skip();
        let start = self.processed.index;
        let count = end.index.saturating_sub(start);
        let room = match self.room_after(ID_LIST_HEADER_MAX_LEN) {
            Some(room) => room / ID_LEN,
            None => return ControlFlow::Break(()),
        };
        if count <= room {
            self.write_id_list(end);
            return ControlFlow::Continue(());
        }
        if room > 0 {
            let index = start + room;
            let bound = self.items.bound_before(index);
            self.write_id_list(Edge { index, bound });
        }
        ControlFlow::Break(())
    }

    pub fn finish(self) -> Vec<u8> {
        self.bytes
    }

    pub fn close_with_rest(mut self) -> Vec<u8> {
        self.write_pending_skip();
        let end = Edge {
            index: self.items.len(),
            bound: Point::INFINITY,
        };
        if self.written.index == end.index {
            self.write_id_list(end);
        } else {
            self.write_fingerprint(end);
        }
        self.bytes
    }

    fn fingerprint_to(&mut self, end: Edge) -> ControlFlow<()> {
        self.write_pending_skip();
        if self.room_after(FINGERPRINT_MAX_LEN).is_none() {
            return ControlFlow::Break(());
        }
        self.write_fingerprint(end);
        ControlFlow::Continue(())
    }

    fn room_after(&self, len: usize) -> Option<usize> {
        self.payload_end.checked_sub(self.bytes.len() + len)
    }

    fn write_pending_skip(&mut self) {
        if self.processed.bound != self.written.bound {
            self.write_range_header(self.processed, MODE_SKIP);
        }
    }

    fn write_fingerprint(&mut self, end: Edge) {
        let fingerprint = self.items.fingerprint(self.written.index..end.index);
        self.write_range_header(end, MODE_FINGERPRINT);
        self.bytes.extend(fingerprint);
    }

    fn write_id_list(&mut self, end: Edge) {
        let range = self.written.index..end.index;
        self.write_range_header(end, MODE_ID_LIST);
        self.write_varint(range.len() as u64);
        self.bytes.reserve(range.len() * ID_LEN);
        for id in self.items.ids(range) {
            self.bytes.extend_from_slice(id);
        }
    }

    fn write_range_header(&mut self, end: Edge, mode: u64) {
        if end.bound == Point::INFINITY {
            self.write_varint(0);
        } else {
            let offset = end.bound.created_at.saturating_sub(self.last_timestamp);
            self.write_varint(offset.saturating_add(1));
            self.last_timestamp = end.bound.created_at;
        }
        let prefix = end.bound.id_without_trailing_zeros();
        self.write_varint(prefix.len() as u64);
        self.bytes.extend_from_slice(prefix);
        self.write_varint(mode);
        self.written = end;
        self.processed = end;
    }

    fn write_varint(&mut self, value: u64) {
        self.bytes.extend(varint(value));
    }
}
