use std::ops::ControlFlow;

use heed::byteorder::{BigEndian, ByteOrder};
use sabotenic_proto::{EventView, Id, KindClass, Pubkey, classify};
use sha2::{Digest, Sha256};

pub(crate) const SHORT_LEN: usize = 16;
pub(crate) type Short = [u8; SHORT_LEN];

pub(crate) const MAX_PREFIX_LEN: usize = SHORT_LEN + 2;
pub(crate) const TAIL_LEN: usize = 24;
const MAX_KEY_LEN: usize = MAX_PREFIX_LEN + TAIL_LEN;

pub(crate) fn short(full: &[u8; 32]) -> Short {
    let mut out = [0; SHORT_LEN];
    out.copy_from_slice(&full[..SHORT_LEN]);
    out
}

fn hash(parts: &[&[u8]]) -> Short {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part);
    }
    short(&hasher.finalize().into())
}

pub(crate) fn tag_key(name: u8, value: &[u8]) -> Short {
    hash(&[&[name], value])
}

pub(crate) fn address_key(kind: u16, pubkey: &Pubkey, d: &str) -> Option<Short> {
    let d = match classify(kind) {
        KindClass::Replaceable => "",
        KindClass::Addressable => d,
        KindClass::Regular | KindClass::Ephemeral => return None,
    };
    Some(hash(&[b"a", &kind.to_be_bytes(), pubkey, d.as_bytes()]))
}

pub(crate) fn ledger_key(topic: &Short, name: &[u8]) -> Vec<u8> {
    [topic, name].concat()
}

pub(crate) const MARK_KEY_LEN: usize = 1 + SHORT_LEN;
pub(crate) type MarkKey = [u8; MARK_KEY_LEN];

const MARK_OF_ID: u8 = b'e';
const MARK_OF_ADDRESS: u8 = b'a';

fn mark_key(target: u8, short: &Short) -> MarkKey {
    let mut out = [0; MARK_KEY_LEN];
    out[0] = target;
    out[1..].copy_from_slice(short);
    out
}

pub(crate) fn id_mark_key(id: &Id, requester: &Pubkey) -> MarkKey {
    mark_key(MARK_OF_ID, &hash(&[b"e", id, requester]))
}

pub(crate) fn address_mark_key(address: &Short) -> MarkKey {
    mark_key(MARK_OF_ADDRESS, address)
}

pub(crate) const MARK_LEN: usize = 1 + 8 + SHORT_LEN;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Mark {
    pub(crate) has_removed: bool,
    pub(crate) requested_at: u64,
    pub(crate) requester: Short,
}

impl Mark {
    pub(crate) fn to_bytes(self) -> [u8; MARK_LEN] {
        let mut out = [0; MARK_LEN];
        out[0] = u8::from(self.has_removed);
        out[1..9].copy_from_slice(&self.requested_at.to_be_bytes());
        out[9..].copy_from_slice(&self.requester);
        out
    }

    pub(crate) fn parse(bytes: &[u8]) -> Option<Self> {
        let bytes: &[u8; MARK_LEN] = bytes.try_into().ok()?;
        Some(Self {
            has_removed: match bytes[0] {
                0 => false,
                1 => true,
                _ => return None,
            },
            requested_at: BigEndian::read_u64(&bytes[1..9]),
            requester: bytes[9..].try_into().ok()?,
        })
    }

    pub(crate) fn merge(self, newer: Self) -> Self {
        Self {
            has_removed: self.has_removed || newer.has_removed,
            requested_at: self.requested_at.max(newer.requested_at),
            requester: self.requester,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Slot(u64);

impl Slot {
    pub(crate) fn new(serial: u64, expires: bool) -> Self {
        Self(serial << 1 | u64::from(expires))
    }

    pub(crate) fn serial(self) -> u64 {
        self.0 >> 1
    }

    pub(crate) fn serial_key(self) -> [u8; 8] {
        self.serial().to_be_bytes()
    }

    pub(crate) fn expires(self) -> bool {
        self.0 & 1 == 1
    }

    pub(crate) fn to_bytes(self) -> [u8; 8] {
        self.0.to_be_bytes()
    }

    pub(crate) fn from_bytes(bytes: &[u8]) -> Option<Self> {
        bytes
            .try_into()
            .ok()
            .map(|bytes| Self(u64::from_be_bytes(bytes)))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Tail {
    pub(crate) inverted_created_at: u64,
    pub(crate) id_head: u64,
    pub(crate) slot: Slot,
}

impl Tail {
    pub(crate) fn new(created_at: u64, id: &Id, slot: Slot) -> Self {
        Self {
            inverted_created_at: !created_at,
            id_head: BigEndian::read_u64(&id[..8]),
            slot,
        }
    }

    pub(crate) fn newest(until: Option<u64>) -> Self {
        Self {
            inverted_created_at: !until.unwrap_or(u64::MAX),
            id_head: 0,
            slot: Slot(0),
        }
    }

    pub(crate) fn oldest(since: Option<u64>) -> Self {
        Self {
            inverted_created_at: !since.unwrap_or(0),
            id_head: u64::MAX,
            slot: Slot(u64::MAX),
        }
    }

    pub(crate) fn created_at(&self) -> u64 {
        !self.inverted_created_at
    }

    pub(crate) fn order(&self) -> (u64, u64) {
        (self.inverted_created_at, self.id_head)
    }

    pub(crate) fn last_of_same_order(self) -> Self {
        Self {
            slot: Slot(u64::MAX),
            ..self
        }
    }

    pub(crate) fn to_bytes(self) -> [u8; TAIL_LEN] {
        let mut out = [0; TAIL_LEN];
        out[..8].copy_from_slice(&self.inverted_created_at.to_be_bytes());
        out[8..16].copy_from_slice(&self.id_head.to_be_bytes());
        out[16..].copy_from_slice(&self.slot.to_bytes());
        out
    }

    pub(crate) fn parse(key: &[u8], prefix_len: usize) -> Option<Self> {
        let bytes: &[u8; TAIL_LEN] = key.get(prefix_len..)?.try_into().ok()?;
        Some(Self {
            inverted_created_at: BigEndian::read_u64(&bytes[..8]),
            id_head: BigEndian::read_u64(&bytes[8..16]),
            slot: Slot(BigEndian::read_u64(&bytes[16..])),
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Prefix {
    bytes: [u8; MAX_PREFIX_LEN],
    len: u8,
}

impl Prefix {
    fn concat(parts: &[&[u8]]) -> Self {
        let mut bytes = [0; MAX_PREFIX_LEN];
        let mut len = 0;
        for part in parts {
            bytes[len..len + part.len()].copy_from_slice(part);
            len += part.len();
        }
        Self {
            bytes,
            len: len as u8,
        }
    }

    pub(crate) fn time() -> Self {
        Self::concat(&[])
    }

    pub(crate) fn author(pubkey: &Pubkey) -> Self {
        Self::concat(&[&short(pubkey)])
    }

    pub(crate) fn author_kind(pubkey: &Pubkey, kind: u16) -> Self {
        Self::concat(&[&short(pubkey), &kind.to_be_bytes()])
    }

    pub(crate) fn kind(kind: u16) -> Self {
        Self::concat(&[&kind.to_be_bytes()])
    }

    pub(crate) fn tag(key: &Short) -> Self {
        Self::concat(&[key])
    }

    pub(crate) fn len(&self) -> usize {
        usize::from(self.len)
    }

    pub(crate) fn as_slice(&self) -> &[u8] {
        &self.bytes[..self.len()]
    }

    pub(crate) fn key(&self, tail: Tail) -> IndexKey {
        let len = self.len();
        let mut bytes = [0; MAX_KEY_LEN];
        bytes[..len].copy_from_slice(&self.bytes[..len]);
        bytes[len..len + TAIL_LEN].copy_from_slice(&tail.to_bytes());
        IndexKey {
            bytes,
            len: len + TAIL_LEN,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct RangeEnd {
    prefix: Prefix,
    since: u64,
}

impl RangeEnd {
    pub(crate) fn new(prefix: Prefix, since: Option<u64>) -> Self {
        Self {
            prefix,
            since: since.unwrap_or(0),
        }
    }

    #[inline(always)]
    pub(crate) fn parse_tail(&self, key: &[u8]) -> ControlFlow<(), Option<Tail>> {
        let Some(bytes) = key.strip_prefix(self.prefix.as_slice()) else {
            return ControlFlow::Break(());
        };
        let tail = Tail::parse(bytes, 0);
        let is_past_end = match tail {
            Some(tail) => tail.created_at() < self.since,
            None => *bytes > Tail::oldest(Some(self.since)).to_bytes()[..],
        };
        if is_past_end {
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(tail)
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct IndexKey {
    bytes: [u8; MAX_KEY_LEN],
    len: usize,
}

impl IndexKey {
    fn from_short(short: &Short) -> Self {
        let mut bytes = [0; MAX_KEY_LEN];
        bytes[..SHORT_LEN].copy_from_slice(short);
        Self {
            bytes,
            len: SHORT_LEN,
        }
    }

    pub(crate) fn as_slice(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

const EXPIRATION_KEY_LEN: usize = 16;

fn expiration_key(expiration: u64, slot: Slot) -> IndexKey {
    let mut bytes = [0; MAX_KEY_LEN];
    bytes[..8].copy_from_slice(&expiration.to_be_bytes());
    bytes[8..EXPIRATION_KEY_LEN].copy_from_slice(&slot.to_bytes());
    IndexKey {
        bytes,
        len: EXPIRATION_KEY_LEN,
    }
}

pub(crate) fn parse_expiration_key(key: &[u8]) -> Option<(u64, Slot)> {
    let key: &[u8; EXPIRATION_KEY_LEN] = key.try_into().ok()?;
    Some((BigEndian::read_u64(&key[..8]), Slot::from_bytes(&key[8..])?))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Index {
    Id,
    Time,
    Author,
    AuthorKind,
    Kind,
    Tag,
    Replaceable,
    Expiration,
}

impl Index {
    pub(crate) const ALL: [Self; 8] = [
        Self::Id,
        Self::Time,
        Self::Author,
        Self::AuthorKind,
        Self::Kind,
        Self::Tag,
        Self::Replaceable,
        Self::Expiration,
    ];
}

#[derive(Debug, Clone, Copy)]
enum IndexValue {
    Empty,
    Kind([u8; 2]),
    Slot([u8; 8]),
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct IndexEntry {
    pub(crate) index: Index,
    pub(crate) key: IndexKey,
    value: IndexValue,
}

impl IndexEntry {
    pub(crate) fn by_id(id: &Id, slot: Slot) -> Self {
        Self {
            index: Index::Id,
            key: IndexKey::from_short(&short(id)),
            value: IndexValue::Slot(slot.to_bytes()),
        }
    }

    pub(crate) fn value(&self) -> &[u8] {
        match &self.value {
            IndexValue::Empty => &[],
            IndexValue::Kind(bytes) => bytes,
            IndexValue::Slot(bytes) => bytes,
        }
    }

    pub(crate) fn may_belong_to_another_event(&self) -> bool {
        matches!(self.index, Index::Id | Index::Replaceable)
    }
}

pub(crate) fn index_entries<E: EventView>(
    ev: &E,
    address: Option<&Short>,
    expiration: Option<u64>,
    slot: Slot,
) -> impl Iterator<Item = IndexEntry> {
    let (pubkey, kind) = (ev.pubkey(), ev.kind());
    let tail = Tail::new(ev.created_at(), ev.id(), slot);
    let to_slot = IndexValue::Slot(slot.to_bytes());
    let entry = |index, key, value| IndexEntry { index, key, value };
    let ordered = |index, prefix: Prefix| entry(index, prefix.key(tail), IndexValue::Empty);

    [
        IndexEntry::by_id(ev.id(), slot),
        ordered(Index::Time, Prefix::time()),
        ordered(Index::Author, Prefix::author(pubkey)),
        ordered(Index::AuthorKind, Prefix::author_kind(pubkey, kind)),
        ordered(Index::Kind, Prefix::kind(kind)),
    ]
    .into_iter()
    .chain(address.map(|a| entry(Index::Replaceable, IndexKey::from_short(a), to_slot)))
    .chain(expiration.map(|at| {
        entry(
            Index::Expiration,
            expiration_key(at, slot),
            IndexValue::Empty,
        )
    }))
    .chain(ev.indexed_tags().map(move |(name, value)| {
        entry(
            Index::Tag,
            Prefix::tag(&tag_key(name, value)).key(tail),
            IndexValue::Kind(kind.to_be_bytes()),
        )
    }))
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use proptest::sample::select;

    use super::*;

    fn prefixes() -> impl Strategy<Value = Prefix> {
        select(vec![
            Prefix::time(),
            Prefix::kind(1),
            Prefix::author(&[1; 32]),
            Prefix::author_kind(&[1; 32], 1),
            Prefix::tag(&[0xfe; SHORT_LEN]),
        ])
    }

    fn keys_from(start: Prefix, since: u64) -> impl Strategy<Value = Vec<u8>> {
        let is_next_range = prop::bool::weighted(0.2);
        let near_since = [since.saturating_sub(1), since, since.saturating_add(1)];
        let ends = || select(vec![0, 1, u64::MAX - 1, u64::MAX]);
        let len = prop_oneof![4 => Just(TAIL_LEN), 3 => 0..=TAIL_LEN + 2];
        (
            is_next_range,
            select(near_since.to_vec()),
            ends(),
            ends(),
            len,
            any::<u8>(),
        )
            .prop_map(
                move |(is_next_range, created_at, id_head, slot, len, filler)| {
                    let mut key = start.as_slice().to_vec();
                    if let Some(last) = key.last_mut().filter(|_| is_next_range) {
                        *last += 1;
                    }
                    let tail = Tail {
                        inverted_created_at: !created_at,
                        id_head,
                        slot: Slot(slot),
                    };
                    let tail = tail.to_bytes();
                    key.extend(tail.iter().chain([&filler; 2]).take(len));
                    key
                },
            )
    }

    fn range_ends_and_keys() -> impl Strategy<Value = (Prefix, Option<u64>, Vec<u8>)> {
        let since = select(vec![None, Some(0), Some(1), Some(100), Some(u64::MAX)]);
        (prefixes(), since).prop_flat_map(|(prefix, since)| {
            let keys = keys_from(prefix, since.unwrap_or(0));
            (Just(prefix), Just(since), keys)
        })
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            failure_persistence: None,
            ..ProptestConfig::with_cases(4_096)
        })]

        #[test]
        fn 範囲の終わりの判定は最後のキーとの辞書順の比較と一致する(
            (prefix, since, key) in range_ends_and_keys(),
        ) {
            let last = prefix.key(Tail::oldest(since));
            let expected = if key.as_slice() <= last.as_slice() {
                ControlFlow::Continue(Tail::parse(&key, prefix.len()))
            } else {
                ControlFlow::Break(())
            };
            prop_assert_eq!(RangeEnd::new(prefix, since).parse_tail(&key), expected);
        }
    }

    #[test]
    fn 末尾キーは新しい順になり同一時刻なら_id_の順になる() {
        let tail = |created_at, id: u8, serial| {
            Tail::new(created_at, &[id; 32], Slot::new(serial, false)).to_bytes()
        };
        assert!(tail(200, 9, 1) < tail(100, 1, 2));
        assert!(tail(100, 1, 9) < tail(100, 2, 1));
        assert!(tail(u64::MAX, 1, 1) < tail(0, 1, 1));
        for created_at in [0, 100, u64::MAX] {
            let t = tail(created_at, 7, 3);
            assert!(Tail::newest(Some(created_at)).to_bytes() <= t);
            assert!(t <= Tail::oldest(Some(created_at)).to_bytes());
        }
    }

    #[test]
    fn 同じ順位の最後の末尾キーは同じ順位のどの通し番号より後で次の順位より前になる() {
        let mut next_id = [7; 32];
        next_id[7] = 8;
        for created_at in [0, 100, u64::MAX] {
            let tail = Tail::new(created_at, &[7; 32], Slot::new(3, false));
            let last = tail.last_of_same_order();
            assert_eq!(last.order(), tail.order());
            assert_eq!(last.created_at(), created_at);
            let newest_slot = Slot::new(u64::MAX >> 1, false);
            assert!(Tail::new(created_at, &[7; 32], newest_slot).to_bytes() < last.to_bytes());
            assert!(last.to_bytes() < Tail::new(created_at, &next_id, Slot(0)).to_bytes());
        }
    }

    #[test]
    fn 末尾キーをデコードできる() {
        let tail = Tail::new(1_700_000_000, &[0xab; 32], Slot::new(42, true));
        let prefix = Prefix::author_kind(&[3; 32], 30023);
        let key = prefix.key(tail);
        assert_eq!(key.as_slice().len(), 42);
        assert_eq!(Tail::parse(key.as_slice(), prefix.len()), Some(tail));
        assert_eq!(Tail::parse(key.as_slice(), 0), None);
        assert_eq!(Tail::parse(&[], 16), None);
    }

    #[test]
    fn 本体への参照値は通し番号と期限マーカーを持つ() {
        let slot = Slot::new(7, true);
        assert!(slot.expires());
        assert_eq!(slot.serial_key(), 7u64.to_be_bytes());
        assert_eq!(Slot::from_bytes(&slot.to_bytes()), Some(slot));
        assert!(!Slot::new(7, false).expires());
        assert_eq!(Slot::from_bytes(&[0; 7]), None);
    }

    #[test]
    fn アドレスキーは置換対象_kind_のみに存在する() {
        let pk = [1; 32];
        assert_eq!(address_key(1, &pk, ""), None);
        assert_eq!(address_key(5, &pk, ""), None);
        assert_eq!(address_key(20000, &pk, ""), None);
        assert_eq!(address_key(10002, &pk, "x"), address_key(10002, &pk, ""));
        assert_ne!(address_key(30023, &pk, "x"), address_key(30023, &pk, ""));
        assert_ne!(address_key(30023, &pk, "x"), address_key(30024, &pk, "x"));
        assert_ne!(
            address_key(30023, &pk, "x"),
            address_key(30023, &[2; 32], "x")
        );
    }

    #[test]
    fn 削除マーカーをデコードでき種別ごとにキーが分かれる() {
        let mark = Mark {
            has_removed: true,
            requested_at: 1_700_000_000,
            requester: [7; SHORT_LEN],
        };
        assert_eq!(Mark::parse(&mark.to_bytes()), Some(mark));
        assert_eq!(Mark::parse(&[]), None);
        assert_eq!(Mark::parse(&[0; 8]), None);
        assert_eq!(Mark::parse(&[2; MARK_LEN]), None);
        let same = [9; SHORT_LEN];
        assert_ne!(
            mark_key(MARK_OF_ID, &same),
            mark_key(MARK_OF_ADDRESS, &same)
        );

        let older = Mark {
            has_removed: false,
            requested_at: 1,
            ..mark
        };
        assert_eq!(older.merge(mark), mark);
        assert_eq!(mark.merge(older), mark);
    }

    #[test]
    fn タグのキーは名前と値の両方で変わる() {
        assert_ne!(tag_key(b't', b"a"), tag_key(b't', b"ab"));
        assert_ne!(tag_key(b't', b"a"), tag_key(b'T', b"a"));
        assert_ne!(tag_key(b't', b""), tag_key(b'd', b""));
    }
}
