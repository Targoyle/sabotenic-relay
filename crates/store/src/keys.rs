use heed::byteorder::{BigEndian, ByteOrder};
use sabotenic_proto::{EventView, Id, KindClass, Pubkey, classify};
use sha2::{Digest, Sha256};

use crate::Result;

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

pub(crate) fn deleted_id_key(id: &Id, requester: &Pubkey) -> Short {
    hash(&[b"e", id, requester])
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Slot(u64);

impl Slot {
    pub(crate) fn new(serial: u64, expires: bool) -> Self {
        Self(serial << 1 | u64::from(expires))
    }

    pub(crate) fn serial_key(self) -> [u8; 8] {
        (self.0 >> 1).to_be_bytes()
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

    pub(crate) fn order(&self) -> (u64, u64) {
        (self.inverted_created_at, self.id_head)
    }

    fn to_bytes(self) -> [u8; TAIL_LEN] {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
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

    pub(crate) fn tag(name: u8, value: &[u8]) -> Self {
        Self::concat(&[&tag_key(name, value)])
    }

    pub(crate) fn len(&self) -> usize {
        usize::from(self.len)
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
pub(crate) struct IndexKey {
    bytes: [u8; MAX_KEY_LEN],
    len: usize,
}

impl IndexKey {
    pub(crate) fn as_slice(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

pub(crate) const EXPIRATION_KEY_LEN: usize = 16;

pub(crate) fn expiration_key(expiration: u64, slot: Slot) -> [u8; EXPIRATION_KEY_LEN] {
    let mut out = [0; EXPIRATION_KEY_LEN];
    out[..8].copy_from_slice(&expiration.to_be_bytes());
    out[8..].copy_from_slice(&slot.to_bytes());
    out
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

pub(crate) fn for_each_index_entry<E: EventView>(
    ev: &E,
    address: Option<&Short>,
    expiration: Option<u64>,
    slot: Slot,
    mut f: impl FnMut(Index, &[u8], &[u8]) -> Result<()>,
) -> Result<()> {
    let (pubkey, kind) = (ev.pubkey(), ev.kind());
    let tail = Tail::new(ev.created_at(), ev.id(), slot);

    f(Index::Id, &short(ev.id()), &slot.to_bytes())?;
    f(Index::Time, Prefix::time().key(tail).as_slice(), &[])?;
    f(
        Index::Author,
        Prefix::author(pubkey).key(tail).as_slice(),
        &[],
    )?;
    f(
        Index::AuthorKind,
        Prefix::author_kind(pubkey, kind).key(tail).as_slice(),
        &[],
    )?;
    f(Index::Kind, Prefix::kind(kind).key(tail).as_slice(), &[])?;
    for (name, value) in ev.indexed_tags() {
        f(
            Index::Tag,
            Prefix::tag(name, value).key(tail).as_slice(),
            &kind.to_be_bytes(),
        )?;
    }
    if let Some(address) = address {
        f(Index::Replaceable, address, &slot.to_bytes())?;
    }
    if let Some(expiration) = expiration {
        f(Index::Expiration, &expiration_key(expiration, slot), &[])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 末尾は新しい順になり_同じ時刻なら_id_の順になる() {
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
    fn 末尾は読み戻せる() {
        let tail = Tail::new(1_700_000_000, &[0xab; 32], Slot::new(42, true));
        let prefix = Prefix::author_kind(&[3; 32], 30023);
        let key = prefix.key(tail);
        assert_eq!(key.as_slice().len(), 42);
        assert_eq!(Tail::parse(key.as_slice(), prefix.len()), Some(tail));
        assert_eq!(Tail::parse(key.as_slice(), 0), None);
        assert_eq!(Tail::parse(&[], 16), None);
    }

    #[test]
    fn 本体を指す値は通し番号と期限の印を持つ() {
        let slot = Slot::new(7, true);
        assert!(slot.expires());
        assert_eq!(slot.serial_key(), 7u64.to_be_bytes());
        assert_eq!(Slot::from_bytes(&slot.to_bytes()), Some(slot));
        assert!(!Slot::new(7, false).expires());
        assert_eq!(Slot::from_bytes(&[0; 7]), None);
    }

    #[test]
    fn アドレスは置き換えの対象になる_kind_だけにある() {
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
    fn タグのキーは名前と値の両方で変わる() {
        assert_ne!(tag_key(b't', b"a"), tag_key(b't', b"ab"));
        assert_ne!(tag_key(b't', b"a"), tag_key(b'T', b"a"));
        assert_ne!(tag_key(b't', b""), tag_key(b'd', b""));
    }
}
