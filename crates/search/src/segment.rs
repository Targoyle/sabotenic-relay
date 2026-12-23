use std::fmt;

use crate::{
    block::{BLOCK_LEN, Block},
    bytes::{Checksum, bits_at, take_varint, u32_at, u64_at},
    error::SegmentError,
    grams::Gram,
};

pub(crate) const MAGIC: [u8; 8] = *b"SBTNSRCH";
pub(crate) const FORMAT_VERSION: u32 = 1;
pub(crate) const GRAMS_PER_GROUP: usize = 64;

const TEXT_RULES_VERSION: u8 = 1;
const HEADER_BYTES: usize = 16;
const FOOTER_BYTES: usize = 64;
const IDS_INDEX_ENTRY_BYTES: usize = 16;
const DICTIONARY_ENTRY_BYTES: usize = 24;
const SKIP_BYTES: usize = 8;

pub(crate) fn text_rules() -> [u8; 4] {
    let (major, minor, update) = char::UNICODE_VERSION;
    [TEXT_RULES_VERSION, major, minor, update]
}

fn or_corrupt<T>(value: Option<T>, what: &'static str) -> Result<T, SegmentError> {
    value.ok_or(SegmentError::Corrupt(what))
}

#[derive(Clone, Copy)]
pub struct Segment<'a> {
    bytes: &'a [u8],
    ids_index: &'a [u8],
    dictionary: &'a [u8],
    dictionary_at: usize,
    doc_count: u32,
    gram_count: u64,
    first_id: u64,
    last_id: u64,
    checksum: u64,
}

impl fmt::Debug for Segment<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Segment")
            .field("bytes", &self.bytes.len())
            .field("doc_count", &self.doc_count)
            .field("gram_count", &self.gram_count)
            .field("first_id", &self.first_id)
            .field("last_id", &self.last_id)
            .finish_non_exhaustive()
    }
}

impl<'a> Segment<'a> {
    pub fn open(bytes: &'a [u8]) -> Result<Self, SegmentError> {
        if !bytes.starts_with(&MAGIC) {
            return Err(SegmentError::NotASegment);
        }
        let version = or_corrupt(u32_at(bytes, MAGIC.len()), "header")?;
        if version != FORMAT_VERSION {
            return Err(SegmentError::UnsupportedFormat(version));
        }
        let rules = or_corrupt(bytes.get(MAGIC.len() + 4..HEADER_BYTES), "header")?;
        if rules != text_rules() {
            return Err(SegmentError::DifferentTextRules);
        }
        let segment = or_corrupt(Self::read_footer(bytes), "footer")?;
        or_corrupt(segment.ids_match_footer(), "range of document ids")?;
        Ok(segment)
    }

    fn read_footer(bytes: &'a [u8]) -> Option<Self> {
        let footer_at = bytes.len().checked_sub(FOOTER_BYTES)?;
        let footer = bytes.get(footer_at..)?;
        let field = |n: usize| u64_at(footer, n * 8);
        let (fields, _) = footer.split_at(FOOTER_BYTES - 8);
        if Checksum::of(fields) != field(7)? {
            return None;
        }
        let doc_count = u32::try_from(field(0)?).ok()?;
        let gram_count = field(3)?;
        let ids_index_at = usize::try_from(field(4)?).ok()?;
        let dictionary_at = usize::try_from(field(5)?).ok()?;
        let dictionary = bytes.get(dictionary_at..footer_at)?;
        let ids_index_len = (doc_count as usize)
            .div_ceil(BLOCK_LEN)
            .checked_mul(IDS_INDEX_ENTRY_BYTES)?;
        let ids_index_end = ids_index_at.checked_add(ids_index_len)?;
        let ids_index = bytes.get(ids_index_at..ids_index_end)?;
        let groups = usize::try_from(gram_count).ok()?.div_ceil(GRAMS_PER_GROUP);
        let is_consistent = ids_index_at >= HEADER_BYTES
            && ids_index_end <= dictionary_at
            && groups.checked_mul(DICTIONARY_ENTRY_BYTES)? == dictionary.len();
        is_consistent.then_some(Self {
            bytes,
            ids_index,
            dictionary,
            dictionary_at,
            doc_count,
            gram_count,
            first_id: field(1)?,
            last_id: field(2)?,
            checksum: field(6)?,
        })
    }

    fn ids_match_footer(&self) -> Option<()> {
        let Some(last) = self.doc_count.checked_sub(1) else {
            return Some(());
        };
        let matches = self.id(0)? == self.first_id
            && self.id(last)? == self.last_id
            && self.last_id.checked_sub(self.first_id)? >= u64::from(last);
        matches.then_some(())
    }

    pub fn verify(&self) -> Result<(), SegmentError> {
        let body = self.bytes.len().checked_sub(FOOTER_BYTES);
        let body = or_corrupt(body.and_then(|len| self.bytes.get(..len)), "length")?;
        if Checksum::of(body) != self.checksum {
            return Err(SegmentError::Corrupt("checksum"));
        }
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.doc_count as usize
    }

    pub fn is_empty(&self) -> bool {
        self.doc_count == 0
    }

    pub fn gram_count(&self) -> u64 {
        self.gram_count
    }

    pub fn size_in_bytes(&self) -> usize {
        self.bytes.len()
    }

    pub fn first_id(&self) -> Option<u64> {
        (!self.is_empty()).then_some(self.first_id)
    }

    pub fn last_id(&self) -> Option<u64> {
        (!self.is_empty()).then_some(self.last_id)
    }

    pub(crate) fn id(&self, ordinal: u32) -> Option<u64> {
        if ordinal >= self.doc_count {
            return None;
        }
        let (block, within) = (ordinal as usize / BLOCK_LEN, ordinal as usize % BLOCK_LEN);
        let first = self.first_id_of_block(block)?;
        let place = u64_at(self.ids_index, block * IDS_INDEX_ENTRY_BYTES + 8)?;
        let width = (place & 0xFF) as u32;
        let packed = self.bytes.get(usize::try_from(place >> 8).ok()?..)?;
        first.checked_add(bits_at(packed, within * width as usize, width)?)
    }

    fn first_id_of_block(&self, block: usize) -> Option<u64> {
        u64_at(self.ids_index, block * IDS_INDEX_ENTRY_BYTES)
    }

    pub(crate) fn ids_up_to(&self, id: u64) -> Option<u32> {
        let blocks = self.ids_index.len() / IDS_INDEX_ENTRY_BYTES;
        let blocks_up_to =
            partition_point(blocks, |block| Some(self.first_id_of_block(block)? <= id))?;
        let Some(block) = blocks_up_to.checked_sub(1) else {
            return Some(0);
        };
        let start = block * BLOCK_LEN;
        let len = (self.len() - start).min(BLOCK_LEN);
        let within = partition_point(len, |n| Some(self.id((start + n) as u32)? <= id))?;
        u32::try_from(start + within).ok()
    }

    pub(crate) fn list(&self, gram: Gram) -> Result<Option<SegmentList<'a>>, SegmentError> {
        let groups = self.dictionary.len() / DICTIONARY_ENTRY_BYTES;
        let groups_up_to = or_corrupt(
            partition_point(groups, |group| {
                let first = u64_at(self.dictionary, group * DICTIONARY_ENTRY_BYTES)?;
                Some(first <= gram.bits())
            }),
            "dictionary",
        )?;
        let Some(group) = groups_up_to.checked_sub(1) else {
            return Ok(None);
        };
        let mut lists = self.lists_of_group(group)?;
        while let Some((found, list)) = lists.next()? {
            if found >= gram {
                return Ok((found == gram).then_some(list));
            }
        }
        Ok(None)
    }

    fn lists_of_group(&self, group: usize) -> Result<GroupLists<'a>, SegmentError> {
        or_corrupt(self.read_group(group), "dictionary")
    }

    fn read_group(&self, group: usize) -> Option<GroupLists<'a>> {
        let at = group * DICTIONARY_ENTRY_BYTES;
        let place = |at: usize| usize::try_from(u64_at(self.dictionary, at)?).ok();
        let first = Gram::from_bits(u64_at(self.dictionary, at)?)?;
        let (lists_at, entries_at) = (place(at + 8)?, place(at + 16)?);
        let end = place(at + DICTIONARY_ENTRY_BYTES + 8).unwrap_or(self.dictionary_at);
        if end > self.dictionary_at {
            return None;
        }
        Some(GroupLists {
            lists: self.bytes.get(lists_at..entries_at)?,
            entries: self.bytes.get(entries_at..end)?,
            before: first,
            read: 0,
            doc_count: self.doc_count,
        })
    }

    pub(crate) fn all_lists(&self) -> AllLists<'a> {
        AllLists {
            segment: *self,
            next_group: 0,
            group: None,
            last: None,
        }
    }
}

fn partition_point(len: usize, mut is_before: impl FnMut(usize) -> Option<bool>) -> Option<usize> {
    let (mut low, mut high) = (0, len);
    while low < high {
        let middle = low + (high - low) / 2;
        if is_before(middle)? {
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    Some(low)
}

struct GroupLists<'a> {
    lists: &'a [u8],
    entries: &'a [u8],
    before: Gram,
    read: usize,
    doc_count: u32,
}

impl<'a> GroupLists<'a> {
    fn next(&mut self) -> Result<Option<(Gram, SegmentList<'a>)>, SegmentError> {
        if self.entries.is_empty() {
            return Ok(None);
        }
        or_corrupt(self.read_entry(), "gram entry").map(Some)
    }

    fn read_entry(&mut self) -> Option<(Gram, SegmentList<'a>)> {
        let gram = take_gram_after(self.before, &mut self.entries)?;
        let is_first = self.read == 0;
        let is_in_order = gram >= self.before && (gram == self.before) == is_first;
        if !is_in_order || self.read == GRAMS_PER_GROUP {
            return None;
        }
        let count = u32::try_from(take_varint(&mut self.entries)?).ok()?;
        let len = usize::try_from(take_varint(&mut self.entries)?).ok()?;
        let (bytes, rest) = self.lists.split_at_checked(len)?;
        self.lists = rest;
        self.before = gram;
        self.read += 1;
        Some((gram, SegmentList::open(bytes, count, self.doc_count)?))
    }
}

fn take_gram_after(before: Gram, bytes: &mut &[u8]) -> Option<Gram> {
    let [a, b, c] = before.chars();
    let tagged = take_varint(bytes)?;
    let added = u32::try_from(tagged >> 2).ok()?;
    let mut next = || u32::try_from(take_varint(bytes)?).ok();
    let chars = match tagged & 3 {
        0 => [a.checked_add(added)?, next()?, next()?],
        1 => [a, b.checked_add(added)?, next()?],
        2 => [a, b, c.checked_add(added)?],
        _ => return None,
    };
    Gram::from_chars(chars)
}

pub(crate) struct AllLists<'a> {
    segment: Segment<'a>,
    next_group: usize,
    group: Option<GroupLists<'a>>,
    last: Option<Gram>,
}

impl<'a> AllLists<'a> {
    pub(crate) fn next(&mut self) -> Result<Option<(Gram, SegmentList<'a>)>, SegmentError> {
        loop {
            if let Some(group) = &mut self.group {
                if let Some((gram, list)) = group.next()? {
                    if self.last.is_some_and(|last| gram <= last) {
                        return Err(SegmentError::Corrupt("order of grams"));
                    }
                    self.last = Some(gram);
                    return Ok(Some((gram, list)));
                }
                self.group = None;
            }
            if self.next_group * DICTIONARY_ENTRY_BYTES >= self.segment.dictionary.len() {
                return Ok(None);
            }
            self.group = Some(self.segment.lists_of_group(self.next_group)?);
            self.next_group += 1;
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct SegmentList<'a> {
    blocks: &'a [u8],
    skips: &'a [u8],
    single_first: u32,
    count: u32,
    doc_count: u32,
}

impl<'a> SegmentList<'a> {
    fn open(mut bytes: &'a [u8], count: u32, doc_count: u32) -> Option<Self> {
        if count == 0 || count > doc_count {
            return None;
        }
        if count as usize <= BLOCK_LEN {
            let single_first = u32::try_from(take_varint(&mut bytes)?).ok()?;
            return Some(Self {
                blocks: bytes,
                skips: &[],
                single_first,
                count,
                doc_count,
            });
        }
        let skips_len = (count as usize).div_ceil(BLOCK_LEN) * SKIP_BYTES;
        let (blocks, skips) = bytes.split_at_checked(bytes.len().checked_sub(skips_len)?)?;
        Some(Self {
            blocks,
            skips,
            single_first: 0,
            count,
            doc_count,
        })
    }

    pub(crate) fn count(&self) -> u32 {
        self.count
    }

    pub(crate) fn block_count(&self) -> usize {
        (self.count as usize).div_ceil(BLOCK_LEN)
    }

    fn first_of_block(&self, n: usize) -> Option<u32> {
        if self.skips.is_empty() {
            return (n == 0).then_some(self.single_first);
        }
        u32_at(self.skips, n * SKIP_BYTES)
    }

    fn end_of_block(&self, n: usize) -> Option<usize> {
        if self.skips.is_empty() {
            return Some(self.blocks.len());
        }
        Some(u32_at(self.skips, n * SKIP_BYTES + 4)? as usize)
    }

    pub(crate) fn load_block(&self, n: usize, block: &mut Block) -> Result<(), SegmentError> {
        or_corrupt(self.decode_block(n, block), "posting list")
    }

    fn decode_block(&self, n: usize, block: &mut Block) -> Option<()> {
        block.clear();
        let start = match n.checked_sub(1) {
            Some(before) => self.end_of_block(before)?,
            None => 0,
        };
        let bytes = self.blocks.get(start..self.end_of_block(n)?)?;
        let is_last = n + 1 == self.block_count();
        let limit = if is_last {
            self.doc_count
        } else {
            self.first_of_block(n + 1)?.min(self.doc_count)
        };
        let len = (self.count as usize - n * BLOCK_LEN).min(BLOCK_LEN);
        block.decode(self.first_of_block(n)?, len, bytes, limit)
    }

    pub(crate) fn load_up_to(&self, max: u32, block: &mut Block) -> Result<bool, SegmentError> {
        let blocks_up_to =
            partition_point(self.block_count(), |n| Some(self.first_of_block(n)? <= max));
        match or_corrupt(blocks_up_to, "posting list")?.checked_sub(1) {
            Some(n) => self.load_block(n, block).map(|()| true),
            None => Ok(false),
        }
    }
}
