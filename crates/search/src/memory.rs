use std::{collections::BTreeMap, fmt};

use crate::{
    arena::Arena,
    block::Block,
    bytes::{take_varint, u32_at},
    cost::count_block_read,
    error::AddError,
    grams::{Gram, collect_document_grams},
    normalize::NormalizedText,
    writer::SegmentWriter,
};

const HEADER_BYTES: usize = 12;
const PAYLOAD_BYTES: [usize; 5] = [8, 12, 28, 60, 116];
const LONGEST_CHUNK: usize = HEADER_BYTES + PAYLOAD_BYTES[4];
const LONGEST_VARINT: usize = 5;
const TREE_BYTES_PER_LIST: usize = 52;

#[derive(Default)]
pub struct MemoryIndex {
    ids: Vec<u64>,
    lists: BTreeMap<Gram, Postings>,
    arena: Arena,
    grams: Vec<Gram>,
}

struct Postings {
    count: u32,
    last: u32,
    tail: u32,
    chunks: u32,
    tail_used: u8,
}

fn payload_bytes(chunk: u32) -> usize {
    PAYLOAD_BYTES[(chunk as usize).min(PAYLOAD_BYTES.len() - 1)]
}

fn header_bytes(chunk: u32) -> usize {
    if chunk == 0 { 0 } else { HEADER_BYTES }
}

fn without_lowest_one(chunk: u32) -> u32 {
    chunk & chunk.wrapping_sub(1)
}

impl MemoryIndex {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, id: u64, text: &NormalizedText) -> Result<(), AddError> {
        if let Some(last) = self.last_id().filter(|last| *last >= id) {
            return Err(AddError::NotNewer { id, last });
        }
        let ordinal = u32::try_from(self.ids.len()).map_err(|_| AddError::Full)?;
        let mut grams = std::mem::take(&mut self.grams);
        collect_document_grams(text.as_str(), &mut grams);
        let fits = ordinal < u32::MAX && self.arena.can_hold(grams.len(), LONGEST_CHUNK);
        if fits {
            for gram in &grams {
                match self.lists.get_mut(gram) {
                    Some(postings) => postings.push(ordinal, &mut self.arena),
                    None => {
                        self.lists.insert(*gram, Postings::of_one(ordinal));
                    }
                }
            }
            self.ids.push(id);
        }
        self.grams = grams;
        if fits { Ok(()) } else { Err(AddError::Full) }
    }

    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    pub fn first_id(&self) -> Option<u64> {
        self.ids.first().copied()
    }

    pub fn last_id(&self) -> Option<u64> {
        self.ids.last().copied()
    }

    pub fn memory_usage(&self) -> usize {
        size_of::<Self>()
            + (self.ids.capacity() + self.grams.capacity()) * size_of::<u64>()
            + self.lists.len() * TREE_BYTES_PER_LIST
            + self.arena.memory_usage()
    }

    pub fn to_segment(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let mut writer = SegmentWriter::start(&mut out);
        for id in &self.ids {
            writer.push_id(*id, &mut out);
        }
        writer.finish_ids(&mut out);
        let mut chunks = Vec::new();
        let mut block = Block::empty();
        for (gram, postings) in &self.lists {
            let list = MemoryList {
                postings,
                arena: &self.arena,
            };
            list.collect_chunks(&mut chunks);
            for (chunk, at) in chunks.iter().rev() {
                list.read_chunk(*chunk, *at, &mut block);
                for ordinal in block.values() {
                    writer.push_ordinal(*ordinal, &mut out);
                }
            }
            writer.finish_list(*gram, &mut out);
        }
        writer.finish(&mut out);
        out
    }

    pub(crate) fn id(&self, ordinal: u32) -> Option<u64> {
        self.ids.get(ordinal as usize).copied()
    }

    pub(crate) fn ids_up_to(&self, id: u64) -> u32 {
        self.ids.partition_point(|known| *known <= id) as u32
    }

    pub(crate) fn list(&self, gram: Gram) -> Option<MemoryList<'_>> {
        Some(MemoryList {
            postings: self.lists.get(&gram)?,
            arena: &self.arena,
        })
    }
}

impl fmt::Debug for MemoryIndex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MemoryIndex")
            .field("len", &self.len())
            .field("lists", &self.lists.len())
            .finish_non_exhaustive()
    }
}

impl Postings {
    fn of_one(ordinal: u32) -> Self {
        Self {
            count: 1,
            last: ordinal,
            tail: 0,
            chunks: 0,
            tail_used: 0,
        }
    }

    fn push(&mut self, ordinal: u32, arena: &mut Arena) {
        if self.chunks == 0 {
            self.tail = arena.allocate(payload_bytes(0));
            self.chunks = 1;
            self.append(self.last, arena);
        }
        if !self.append(ordinal - self.last, arena) {
            self.start_chunk(ordinal, arena);
        }
        self.last = ordinal;
        self.count += 1;
    }

    fn append(&mut self, value: u32, arena: &mut Arena) -> bool {
        let mut encoded = [0; LONGEST_VARINT];
        let len = encode_varint(value, &mut encoded);
        let chunk = self.chunks - 1;
        let start = usize::from(self.tail_used);
        if start + len > payload_bytes(chunk) {
            return false;
        }
        let payload = arena.slice_mut(self.tail + header_bytes(chunk) as u32, payload_bytes(chunk));
        payload[start..start + len].copy_from_slice(&encoded[..len]);
        self.tail_used += len as u8;
        true
    }

    fn start_chunk(&mut self, first: u32, arena: &mut Arena) {
        let chunk = self.chunks;
        let previous = self.tail;
        let mut jump = previous;
        for passed in 0..chunk.trailing_zeros() {
            debug_assert!(chunk > 1 << passed);
            jump = read_jump(jump, arena);
        }
        self.tail = arena.allocate(HEADER_BYTES + payload_bytes(chunk));
        let header = arena.slice_mut(self.tail, HEADER_BYTES);
        header[..4].copy_from_slice(&previous.to_le_bytes());
        header[4..8].copy_from_slice(&jump.to_le_bytes());
        header[8..].copy_from_slice(&first.to_le_bytes());
        self.chunks += 1;
        self.tail_used = 0;
    }
}

fn encode_varint(value: u32, encoded: &mut [u8; LONGEST_VARINT]) -> usize {
    let mut left = value;
    let mut len = 0;
    while left >= 0x80 {
        encoded[len] = left as u8 | 0x80;
        left >>= 7;
        len += 1;
    }
    encoded[len] = left as u8;
    len + 1
}

fn read_header(at: u32, field: usize, arena: &Arena) -> u32 {
    u32_at(arena.slice(at, HEADER_BYTES), field * 4).unwrap_or(0)
}

fn read_previous(at: u32, arena: &Arena) -> u32 {
    read_header(at, 0, arena)
}

fn read_jump(at: u32, arena: &Arena) -> u32 {
    read_header(at, 1, arena)
}

fn read_first(chunk: u32, at: u32, arena: &Arena) -> u32 {
    if chunk > 0 {
        return read_header(at, 2, arena);
    }
    let mut payload = arena.slice(at, payload_bytes(0));
    take_varint(&mut payload).unwrap_or(0) as u32
}

#[derive(Clone, Copy)]
pub(crate) struct MemoryList<'a> {
    postings: &'a Postings,
    arena: &'a Arena,
}

impl MemoryList<'_> {
    pub(crate) fn count(&self) -> u32 {
        self.postings.count
    }

    pub(crate) fn load_up_to(&self, max: u32, block: &mut Block) -> bool {
        let Postings {
            last, tail, chunks, ..
        } = *self.postings;
        if last <= max && chunks == 0 {
            block.clear();
            block.push(last);
            return true;
        }
        if chunks == 0 {
            return false;
        }
        let (mut chunk, mut at) = (chunks - 1, tail);
        while read_first(chunk, at, self.arena) > max {
            if chunk == 0 {
                return false;
            }
            let (jumped, jump_at) = (without_lowest_one(chunk), read_jump(at, self.arena));
            if read_first(jumped, jump_at, self.arena) > max {
                (chunk, at) = (jumped, jump_at);
            } else {
                (chunk, at) = (chunk - 1, read_previous(at, self.arena));
            }
        }
        self.read_chunk(chunk, at, block);
        true
    }

    fn collect_chunks(&self, chunks: &mut Vec<(u32, u32)>) {
        chunks.clear();
        let mut at = self.postings.tail;
        for chunk in (0..self.postings.chunks).rev() {
            chunks.push((chunk, at));
            if chunk > 0 {
                at = read_previous(at, self.arena);
            }
        }
        if chunks.is_empty() {
            chunks.push((0, 0));
        }
    }

    fn read_chunk(&self, chunk: u32, at: u32, block: &mut Block) {
        count_block_read();
        block.clear();
        if self.postings.chunks == 0 {
            block.push(self.postings.last);
            return;
        }
        let mut payload = (self.arena).slice(at + header_bytes(chunk) as u32, payload_bytes(chunk));
        let mut value = if chunk == 0 {
            take_varint(&mut payload).unwrap_or(0) as u32
        } else {
            read_first(chunk, at, self.arena)
        };
        block.push(value);
        while let Some(gap) = take_varint(&mut payload).filter(|gap| *gap > 0) {
            value += gap as u32;
            block.push(value);
        }
    }
}
