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

pub(crate) const LONGEST_VALUE_INSIDE_TERM: usize = 37;

#[derive(Debug, Clone, PartialEq, Eq)]
struct ShortTag {
    name: u8,
    len: u8,
    bytes: [u8; LONGEST_VALUE_INSIDE_TERM],
}

impl ShortTag {
    fn new(name: u8, value: &[u8]) -> Option<Self> {
        let len = u8::try_from(value.len()).ok()?;
        let mut bytes = [0; LONGEST_VALUE_INSIDE_TERM];
        bytes.get_mut(..value.len())?.copy_from_slice(value);
        Some(Self { name, len, bytes })
    }

    fn value(&self) -> &[u8] {
        &self.bytes[..usize::from(self.len)]
    }
}

const ID_DOMAIN: u32 = 0;
const AUTHOR_DOMAIN: u32 = 1;
const TAG_DOMAIN: u32 = 0x100;
const ANY: u32 = 0x1_0000;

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
    holds: u32,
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

    pub(crate) fn release_next_empty_segment(&mut self) -> Option<usize> {
        self.terms.release_next_empty_segment()
    }

    pub(crate) fn dismantle_some(&mut self) -> Option<usize> {
        self.terms
            .dismantle_some()
            .or_else(|| self.table.dismantle_some())
    }

    #[inline]
    fn hash(&self, key: Key) -> u32 {
        let (value, domain): (&[u8], u32) = match key {
            Key::Id(id) => (id, ID_DOMAIN),
            Key::Author(pubkey) => (pubkey, AUTHOR_DOMAIN),
            Key::Tag(name, value) => (value, TAG_DOMAIN | u32::from(name)),
            Key::Kind(kind) => return self.hashing.hash_of_small(u32::from(kind)),
            Key::Any => return self.hashing.hash_of_small(ANY),
        };
        let mut hasher = self.hashing.hasher();
        hasher.write(value);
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

    pub(crate) fn hold(&mut self, key: Key) -> u32 {
        let hash = self.hash(key);
        let known = self.find_hashed(hash, key);
        self.hold_known_or_add(known, hash, || OwnedKey::new(key))
    }

    pub(crate) fn hold_same_as(&mut self, from: &Self, id: u32) -> u32 {
        let Term { key, hash, .. } = &from.terms[id];
        let known = self.table.find(*hash, |id| self.terms[id].key == *key);
        self.hold_known_or_add(known, *hash, || key.clone())
    }

    #[inline]
    fn hold_known_or_add(
        &mut self,
        known: Option<u32>,
        hash: u32,
        key: impl FnOnce() -> OwnedKey,
    ) -> u32 {
        match known {
            Some(id) => {
                self.terms[id].holds += 1;
                id
            }
            None => self.add_held(hash, key()),
        }
    }

    fn add_held(&mut self, hash: u32, key: OwnedKey) -> u32 {
        self.long_key_bytes += key.heap_bytes();
        let id = self.terms.insert(Term {
            key,
            postings: Postings::default(),
            hash,
            holds: 1,
        });
        self.table.insert(hash, id);
        self.marks.make_room_for(id);
        id
    }

    pub(crate) fn sort_and_release_repeated(&mut self, ids: &mut Vec<u32>) {
        ids.sort_unstable();
        ids.dedup_by(|id, kept| {
            let is_repeated = id == kept;
            if is_repeated {
                self.release(*id);
            }
            is_repeated
        });
    }

    pub(crate) fn turn_hold_into_posting(&mut self, id: u32, posting: Posting) -> u32 {
        let term = &mut self.terms[id];
        term.holds -= 1;
        term.postings.push(posting, &mut self.postings_bytes)
    }

    pub(crate) fn unpost(&mut self, id: u32, pos: u32) -> Option<Owner> {
        let postings = &mut self.terms[id].postings;
        let moved = postings.swap_remove(pos, &mut self.postings_bytes);
        self.drop_if_unused(id);
        moved
    }

    pub(crate) fn release(&mut self, id: u32) {
        self.terms[id].holds -= 1;
        self.drop_if_unused(id);
    }

    fn drop_if_unused(&mut self, id: u32) {
        let term = &self.terms[id];
        if term.holds == 0 && term.postings.is_empty() {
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

    pub(crate) fn free_mark_bytes(&self) -> usize {
        self.marks.free_bytes(self.terms.len())
    }
}

#[cfg(test)]
impl Terms {
    pub(crate) fn len(&self) -> usize {
        self.terms.len()
    }

    pub(crate) fn check(&self, posted: &[usize], held: &[usize]) {
        let count = |counts: &[usize], id: u32| counts.get(id as usize).copied().unwrap_or(0);
        let (mut postings, mut long_keys) = (0, 0);
        for (id, term) in self.terms.iter() {
            assert_eq!(term.postings.len(), count(posted, id));
            assert_eq!(term.holds as usize, count(held, id));
            assert!(!term.postings.is_empty() || term.holds > 0);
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
    fn 十六進数の値は半分のサイズで保持し元の値とのみ一致する() {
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
    fn 値は長さによらず元の値とのみ一致し短ければヒープ確保しない() {
        for len in [0, 1, 36, 37, 38, 255, 256, 5000] {
            let value = vec![b'x'; len];
            let key = OwnedKey::new(Key::Tag(b't', &value));
            assert_eq!(
                key.heap_bytes() == 0,
                len <= LONGEST_VALUE_INSIDE_TERM,
                "{len}"
            );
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
    fn 種別が異なれば別の語になる() {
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
        let hold_twice = |terms: &mut Terms, hold: &dyn Fn(&mut Terms, usize) -> u32| {
            let mut ids: Vec<u32> = (0..2 * keys.len()).map(|n| hold(terms, n)).collect();
            terms.sort_and_release_repeated(&mut ids);
            assert_eq!((ids.len(), terms.len()), (keys.len(), keys.len()));
            ids
        };
        let ids = hold_twice(&mut terms, &|terms, n| terms.hold(keys[n % keys.len()]));
        let mut other = Terms::new(terms.hashing.clone());
        hold_twice(&mut other, &|other, n| {
            other.hold_same_as(&terms, ids[n % ids.len()])
        });
        for key in keys {
            assert!(terms.find(key).is_some());
            assert!(other.find(key).is_some());
        }
        for id in ids {
            terms.release(id);
        }
        assert_eq!(terms.len(), 0);
        assert!(keys.iter().all(|&key| terms.find(key).is_none()));
    }

    #[test]
    fn 語のサイズは_64_バイト() {
        assert_eq!(size_of::<Term>(), 64);
    }
}
