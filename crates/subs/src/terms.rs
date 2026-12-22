use std::hash::Hasher;

use sabotenic_proto::{Id, Pubkey};

use crate::{
    hash::SecretSeeded,
    marks::Marks,
    memory::allocated,
    postings::{Owner, Posting, Postings},
    slab::Slab,
    table::IdTable,
};

#[derive(Debug, Clone, Copy)]
pub(crate) enum Key<'a> {
    Id(&'a Id),
    Author(&'a Pubkey),
    Tag(u8, &'a [u8]),
    Kind(u16),
    Any,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum OwnedKey {
    Id(Id),
    Author(Pubkey),
    HexTag(u8, [u8; 32]),
    ShortTag(ShortTag),
    Tag(u8, Box<[u8]>),
    Kind(u16),
    Any,
}

const SHORT: usize = 37;

#[derive(Debug, Clone, PartialEq, Eq)]
struct ShortTag {
    name: u8,
    len: u8,
    bytes: [u8; SHORT],
}

impl ShortTag {
    fn new(name: u8, value: &[u8]) -> Option<Self> {
        let len = u8::try_from(value.len()).ok()?;
        let mut bytes = [0; SHORT];
        bytes.get_mut(..value.len())?.copy_from_slice(value);
        Some(Self { name, len, bytes })
    }

    fn value(&self) -> &[u8] {
        &self.bytes[..usize::from(self.len)]
    }
}

const ID_DOMAIN: u32 = 0;
const AUTHOR_DOMAIN: u32 = 1;
const ANY_DOMAIN: u32 = 2;
const TAG_DOMAIN: u32 = 0x100;
const KIND_DOMAIN: u32 = 0x1_0000;

const HEX: &[u8; 16] = b"0123456789abcdef";

fn decode_hex(value: &[u8]) -> Option<[u8; 32]> {
    let digit = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    };
    let (pairs, rest) = value.as_chunks::<2>();
    if pairs.len() != 32 || !rest.is_empty() {
        return None;
    }
    let mut bytes = [0; 32];
    for (byte, [high, low]) in bytes.iter_mut().zip(pairs) {
        *byte = digit(*high)? << 4 | digit(*low)?;
    }
    Some(bytes)
}

fn hex_eq(bytes: &[u8; 32], value: &[u8]) -> bool {
    let (pairs, rest) = value.as_chunks::<2>();
    pairs.len() == 32
        && rest.is_empty()
        && bytes.iter().zip(pairs).all(|(byte, [high, low])| {
            HEX[usize::from(byte >> 4)] == *high && HEX[usize::from(byte & 15)] == *low
        })
}

impl OwnedKey {
    fn new(key: Key) -> Self {
        match key {
            Key::Id(id) => Self::Id(*id),
            Key::Author(pubkey) => Self::Author(*pubkey),
            Key::Tag(name, value) => {
                if let Some(bytes) = decode_hex(value) {
                    Self::HexTag(name, bytes)
                } else if let Some(short) = ShortTag::new(name, value) {
                    Self::ShortTag(short)
                } else {
                    Self::Tag(name, value.into())
                }
            }
            Key::Kind(kind) => Self::Kind(kind),
            Key::Any => Self::Any,
        }
    }

    #[inline]
    fn is(&self, key: Key) -> bool {
        match (self, key) {
            (Self::Id(a), Key::Id(b)) | (Self::Author(a), Key::Author(b)) => a == b,
            (Self::HexTag(a, bytes), Key::Tag(b, value)) => *a == b && hex_eq(bytes, value),
            (Self::ShortTag(short), Key::Tag(name, value)) => {
                short.name == name && short.value() == value
            }
            (Self::Tag(a, x), Key::Tag(b, y)) => *a == b && **x == *y,
            (Self::Kind(a), Key::Kind(b)) => *a == b,
            (Self::Any, Key::Any) => true,
            _ => false,
        }
    }

    fn heap_bytes(&self) -> usize {
        match self {
            Self::Tag(_, value) => allocated(value.len()),
            _ => 0,
        }
    }
}

#[derive(Debug)]
struct Term {
    key: OwnedKey,
    postings: Postings,
    hash: u32,
    held_for_check: u32,
}

#[derive(Debug)]
pub(crate) struct Terms {
    terms: Slab<Term>,
    table: IdTable,
    pub(crate) hashing: SecretSeeded,
    marks: Marks,
    postings_bytes: usize,
    long_key_bytes: usize,
}

impl Terms {
    pub(crate) fn new(hashing: SecretSeeded) -> Self {
        Self {
            terms: Slab::new(),
            table: IdTable::default(),
            hashing,
            marks: Marks::default(),
            postings_bytes: 0,
            long_key_bytes: 0,
        }
    }

    pub(crate) fn with_room_for(other: &Self) -> Self {
        Self {
            terms: Slab::with_capacity(other.terms.len()),
            table: IdTable::with_capacity(other.table.len()),
            ..Self::new(other.hashing.clone())
        }
    }

    pub(crate) fn dismantle_some(&mut self) -> Option<usize> {
        self.terms
            .dismantle_some()
            .or_else(|| self.table.dismantle_some())
    }

    #[inline]
    fn hash(&self, key: Key) -> u32 {
        let mut hasher = self.hashing.hasher();
        let domain = match key {
            Key::Id(id) => {
                hasher.write(id);
                ID_DOMAIN
            }
            Key::Author(pubkey) => {
                hasher.write(pubkey);
                AUTHOR_DOMAIN
            }
            Key::Tag(name, value) => {
                hasher.write(value);
                TAG_DOMAIN | u32::from(name)
            }
            Key::Kind(kind) => KIND_DOMAIN | u32::from(kind),
            Key::Any => ANY_DOMAIN,
        };
        hasher.write_u32(domain);
        self.hashing.shorten(hasher.finish())
    }

    #[inline]
    fn find_hashed(&self, hash: u32, key: Key) -> Option<u32> {
        self.table.find(hash, |id| self.terms[id].key.is(key))
    }

    #[inline]
    pub(crate) fn find(&self, key: Key) -> Option<u32> {
        self.find_hashed(self.hash(key), key)
    }

    fn intern(&mut self, key: Key) -> u32 {
        let hash = self.hash(key);
        self.find_hashed(hash, key)
            .unwrap_or_else(|| self.add(hash, OwnedKey::new(key)))
    }

    fn adopt(&mut self, from: &Self, id: u32) -> u32 {
        let Term { key, hash, .. } = &from.terms[id];
        self.table
            .find(*hash, |id| self.terms[id].key == *key)
            .unwrap_or_else(|| self.add(*hash, key.clone()))
    }

    fn add(&mut self, hash: u32, key: OwnedKey) -> u32 {
        self.long_key_bytes += key.heap_bytes();
        let id = self.terms.insert(Term {
            key,
            postings: Postings::default(),
            hash,
            held_for_check: 0,
        });
        self.table.insert(hash, id);
        self.marks.make_room_for(id);
        id
    }

    pub(crate) fn intern_all<'a>(&mut self, keys: impl Iterator<Item = Key<'a>>) -> Box<[u32]> {
        let mut ids: Vec<u32> = keys.map(|key| self.intern(key)).collect();
        ids.sort_unstable();
        ids.dedup();
        ids.into_boxed_slice()
    }

    pub(crate) fn adopt_all(&mut self, from: &Self, ids: impl Iterator<Item = u32>) -> Box<[u32]> {
        let mut ids: Box<[u32]> = ids.map(|id| self.adopt(from, id)).collect();
        ids.sort_unstable();
        ids
    }

    pub(crate) fn post(&mut self, id: u32, posting: Posting) -> u32 {
        let postings = &mut self.terms[id].postings;
        let before = postings.heap_bytes();
        let pos = postings.push(posting);
        self.postings_bytes += postings.heap_bytes() - before;
        pos
    }

    pub(crate) fn unpost(&mut self, id: u32, pos: u32) -> Option<Owner> {
        let postings = &mut self.terms[id].postings;
        self.postings_bytes -= postings.heap_bytes();
        let moved = postings.swap_remove(pos);
        self.postings_bytes += postings.heap_bytes();
        self.drop_if_unused(id);
        moved
    }

    pub(crate) fn hold(&mut self, id: u32) {
        self.terms[id].held_for_check += 1;
    }

    pub(crate) fn release(&mut self, id: u32) {
        self.terms[id].held_for_check -= 1;
        self.drop_if_unused(id);
    }

    fn drop_if_unused(&mut self, id: u32) {
        let term = &self.terms[id];
        if term.held_for_check == 0 && term.postings.is_empty() {
            self.table.remove(term.hash, id);
            let term = self.terms.remove(id);
            self.long_key_bytes -= term.key.heap_bytes();
        }
    }

    #[inline]
    pub(crate) fn postings(&self, id: u32) -> &Postings {
        &self.terms[id].postings
    }

    #[inline]
    pub(crate) fn mark(&mut self, id: u32) -> bool {
        self.marks.set(id)
    }

    pub(crate) fn unmark(&mut self, ids: &[u32]) {
        ids.iter().for_each(|&id| self.marks.clear(id));
    }

    #[inline]
    pub(crate) fn marks(&self) -> &Marks {
        &self.marks
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        self.postings_bytes
            + self.long_key_bytes
            + self.terms.heap_bytes()
            + self.table.heap_bytes()
            + self.marks.heap_bytes()
    }

    pub(crate) fn long_key_bytes(&self) -> usize {
        self.long_key_bytes
    }

    pub(crate) fn free_bytes(&self) -> usize {
        self.terms.free_bytes() + self.table.free_bytes()
    }
}

#[cfg(test)]
impl Terms {
    pub(crate) fn len(&self) -> usize {
        self.terms.len()
    }

    pub(crate) fn check(&self, posted: &[usize], held_for_check: &[usize]) {
        let count = |counts: &[usize], id: u32| counts.get(id as usize).copied().unwrap_or(0);
        let (mut postings, mut long_keys) = (0, 0);
        for (id, term) in self.terms.iter() {
            assert_eq!(term.postings.len(), count(posted, id));
            assert_eq!(term.held_for_check as usize, count(held_for_check, id));
            assert!(!term.postings.is_empty() || term.held_for_check > 0);
            assert_eq!(self.table.find(term.hash, |other| other == id), Some(id));
            postings += term.postings.heap_bytes();
            long_keys += term.key.heap_bytes();
        }
        assert_eq!(self.table.len(), self.terms.len());
        assert_eq!(self.postings_bytes, postings);
        assert_eq!(self.long_key_bytes, long_keys);
        assert!(self.marks.is_clear());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 十六進数の値は半分の大きさで持ち_元の値とだけ等しい() {
        let hex = "00ff1234567890abcdef00ff1234567890abcdef00ff1234567890abcdef0a9f";
        let key = OwnedKey::new(Key::Tag(b'e', hex.as_bytes()));
        assert!(matches!(key, OwnedKey::HexTag(b'e', _)));
        assert_eq!(key.heap_bytes(), 0);
        assert!(key.is(Key::Tag(b'e', hex.as_bytes())));
        assert!(!key.is(Key::Tag(b'p', hex.as_bytes())));
        assert!(!key.is(Key::Tag(b'e', hex.to_uppercase().as_bytes())));
        assert!(!key.is(Key::Tag(b'e', &hex.as_bytes()[..63])));
        assert!(!key.is(Key::Tag(b'e', format!("{hex}0").as_bytes())));
        assert!(!key.is(Key::Tag(b'e', b"")));

        for value in [
            hex.to_uppercase(),
            hex[..62].to_string(),
            hex[..63].to_string(),
            format!("{hex}00"),
            hex.replace('9', "g"),
            String::new(),
        ] {
            let key = OwnedKey::new(Key::Tag(b'e', value.as_bytes()));
            assert!(!matches!(key, OwnedKey::HexTag(..)), "{value}");
            assert!(key.is(Key::Tag(b'e', value.as_bytes())));
            assert!(!key.is(Key::Tag(b'e', hex.as_bytes())));
        }
    }

    #[test]
    fn 値は長さによらず元の値とだけ等しく_短ければ確保をしない() {
        for len in [0, 1, 36, 37, 38, 255, 256, 5000] {
            let value = vec![b'x'; len];
            let key = OwnedKey::new(Key::Tag(b't', &value));
            assert_eq!(key.heap_bytes() == 0, len <= SHORT, "{len}");
            assert!(key.is(Key::Tag(b't', &value)));
            assert!(!key.is(Key::Tag(b'd', &value)));
            assert!(!key.is(Key::Tag(b't', &vec![b'x'; len + 1])));
            assert!(!key.is(Key::Tag(b't', &[&value[..], b"\0"].concat())));
            if let Some(shorter) = value.get(1..) {
                assert!(!key.is(Key::Tag(b't', shorter)));
            }
        }
    }

    #[test]
    fn 種類が違えば別の語になる() {
        let mut terms = Terms::new(SecretSeeded::new());
        let bytes = [7; 32];
        let keys = [
            Key::Id(&bytes),
            Key::Author(&bytes),
            Key::Tag(b'e', &bytes),
            Key::Tag(b'p', &bytes),
            Key::Tag(b'p', b""),
            Key::Kind(7),
            Key::Any,
        ];
        let ids = terms.intern_all(keys.into_iter().chain(keys));
        assert_eq!(ids.len(), keys.len());
        for key in keys {
            assert!(terms.find(key).is_some());
        }
        let mut other = Terms::with_room_for(&terms);
        let adopted = other.adopt_all(&terms, ids.iter().chain(&ids).copied());
        assert_eq!(adopted.len(), 2 * keys.len());
        assert_eq!(other.len(), keys.len());
        for key in keys {
            assert!(other.find(key).is_some());
        }
        for id in ids {
            terms.hold(id);
            terms.release(id);
        }
        assert_eq!(terms.len(), 0);
        assert!(keys.iter().all(|&key| terms.find(key).is_none()));
    }

    #[test]
    fn 語の大きさは_64_バイト() {
        assert_eq!(size_of::<Term>(), 64);
    }
}
