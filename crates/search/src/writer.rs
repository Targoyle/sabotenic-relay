use crate::{
    block::{BLOCK_LEN, Block},
    bytes::{Checksum, pack_bits, push_varint},
    grams::Gram,
    segment::{FORMAT_VERSION, GRAMS_PER_GROUP, MAGIC, text_rules},
};

pub(crate) struct SegmentWriter {
    written: u64,
    checksum: Checksum,
    ids: IdsWriter,
    list: ListWriter,
    group: GroupWriter,
    dictionary: Vec<u8>,
    gram_count: u64,
}

struct IdsWriter {
    pending: Vec<u64>,
    count: u32,
    first: u64,
    last: u64,
    index: Vec<u8>,
    index_at: u64,
}

struct ListWriter {
    block: Block,
    count: u32,
    start: u64,
    skips: Vec<u8>,
}

struct GroupWriter {
    first: Gram,
    last: Gram,
    len: usize,
    lists_at: u64,
    entries: Vec<u8>,
}

impl SegmentWriter {
    pub(crate) fn start(out: &mut Vec<u8>) -> Self {
        let no_gram = Gram::default();
        let mut writer = Self {
            written: 0,
            checksum: Checksum::default(),
            ids: IdsWriter {
                pending: Vec::with_capacity(BLOCK_LEN),
                count: 0,
                first: 0,
                last: 0,
                index: Vec::new(),
                index_at: 0,
            },
            list: ListWriter {
                block: Block::empty(),
                count: 0,
                start: 0,
                skips: Vec::new(),
            },
            group: GroupWriter {
                first: no_gram,
                last: no_gram,
                len: 0,
                lists_at: 0,
                entries: Vec::new(),
            },
            dictionary: Vec::new(),
            gram_count: 0,
        };
        writer.append(out, |out| {
            out.extend(MAGIC);
            out.extend(FORMAT_VERSION.to_le_bytes());
            out.extend(text_rules());
        });
        writer
    }

    fn append(&mut self, out: &mut Vec<u8>, write: impl FnOnce(&mut Vec<u8>)) {
        let start = out.len();
        write(out);
        let added = &out[start..];
        self.checksum.update(added);
        self.written += added.len() as u64;
    }

    pub(crate) fn push_id(&mut self, id: u64, out: &mut Vec<u8>) {
        if self.ids.count == 0 {
            self.ids.first = id;
        }
        self.ids.last = id;
        self.ids.count += 1;
        self.ids.pending.push(id);
        if self.ids.pending.len() == BLOCK_LEN {
            self.flush_ids(out);
        }
    }

    pub(crate) fn id_count(&self) -> u32 {
        self.ids.count
    }

    pub(crate) fn last_id(&self) -> Option<u64> {
        (self.ids.count > 0).then_some(self.ids.last)
    }

    fn flush_ids(&mut self, out: &mut Vec<u8>) {
        let pending = std::mem::take(&mut self.ids.pending);
        if let (Some(first), Some(last)) = (pending.first(), pending.last()) {
            let width = u64::BITS - (last - first).leading_zeros();
            self.ids.index.extend(first.to_le_bytes());
            let place = self.written << 8 | u64::from(width);
            self.ids.index.extend(place.to_le_bytes());
            let offsets = pending.iter().map(|id| id - first);
            self.append(out, |out| pack_bits(offsets, width, out));
        }
        self.ids.pending = pending;
        self.ids.pending.clear();
    }

    pub(crate) fn finish_ids(&mut self, out: &mut Vec<u8>) {
        self.flush_ids(out);
        self.ids.index_at = self.written;
        let index = std::mem::take(&mut self.ids.index);
        self.append(out, |out| out.extend(index));
    }

    pub(crate) fn push_ordinal(&mut self, ordinal: u32, out: &mut Vec<u8>) {
        if self.list.count == 0 {
            self.list.start = self.written;
        }
        if self.list.block.is_full() {
            self.flush_block(out);
        }
        self.list.block.push(ordinal);
        self.list.count += 1;
    }

    fn flush_block(&mut self, out: &mut Vec<u8>) {
        let block = std::mem::replace(&mut self.list.block, Block::empty());
        self.append(out, |out| block.encode_after_first(out));
        let end = (self.written - self.list.start) as u32;
        if let Some(first) = block.values().first() {
            self.list.skips.extend(first.to_le_bytes());
            self.list.skips.extend(end.to_le_bytes());
        }
    }

    pub(crate) fn finish_list(&mut self, gram: Gram, out: &mut Vec<u8>) {
        if self.list.count == 0 {
            return;
        }
        if self.list.skips.is_empty() {
            let block = std::mem::replace(&mut self.list.block, Block::empty());
            self.append(out, |out| {
                push_varint(out, block.values().first().copied().unwrap_or(0).into());
                block.encode_after_first(out);
            });
        } else {
            self.flush_block(out);
            let mut skips = std::mem::take(&mut self.list.skips);
            self.append(out, |out| out.extend(&skips));
            skips.clear();
            self.list.skips = skips;
        }
        if self.group.len == 0 {
            self.group.first = gram;
            self.group.last = gram;
            self.group.lists_at = self.list.start;
        }
        let entries = &mut self.group.entries;
        push_gram_after(self.group.last, gram, entries);
        push_varint(entries, self.list.count.into());
        push_varint(entries, self.written - self.list.start);
        self.group.last = gram;
        self.group.len += 1;
        self.gram_count += 1;
        self.list.count = 0;
        if self.group.len == GRAMS_PER_GROUP {
            self.flush_group(out);
        }
    }

    fn flush_group(&mut self, out: &mut Vec<u8>) {
        if self.group.len == 0 {
            return;
        }
        self.dictionary
            .extend(self.group.first.bits().to_le_bytes());
        self.dictionary.extend(self.group.lists_at.to_le_bytes());
        self.dictionary.extend(self.written.to_le_bytes());
        let mut entries = std::mem::take(&mut self.group.entries);
        self.append(out, |out| out.extend(&entries));
        entries.clear();
        self.group.entries = entries;
        self.group.len = 0;
    }

    pub(crate) fn finish(&mut self, out: &mut Vec<u8>) {
        self.flush_group(out);
        let dictionary_at = self.written;
        let dictionary = std::mem::take(&mut self.dictionary);
        self.append(out, |out| out.extend(dictionary));
        let footer = [
            u64::from(self.ids.count),
            self.ids.first,
            self.ids.last,
            self.gram_count,
            self.ids.index_at,
            dictionary_at,
            self.checksum.clone().finish(),
        ];
        let start = out.len();
        out.extend(footer.iter().flat_map(|field| field.to_le_bytes()));
        let footer_checksum = Checksum::of(&out[start..]);
        out.extend(footer_checksum.to_le_bytes());
    }
}

fn push_gram_after(before: Gram, gram: Gram, out: &mut Vec<u8>) {
    let ([a, b, c], [next_a, next_b, next_c]) = (before.chars(), gram.chars());
    if next_a != a {
        push_varint(out, u64::from(next_a - a) << 2);
        push_varint(out, next_b.into());
        push_varint(out, next_c.into());
    } else if next_b != b {
        push_varint(out, u64::from(next_b - b) << 2 | 1);
        push_varint(out, next_c.into());
    } else {
        push_varint(out, u64::from(next_c - c) << 2 | 2);
    }
}
