use heed::byteorder::{BigEndian, ByteOrder};
use sabotenic_proto::{Event, EventView, Filter, Id, Pubkey};

use crate::keys::{SHORT_LEN, Short};
use crate::{Result, StoreError};

const FORMAT: u8 = 2;
const FLAG_EXPIRATION: u8 = 1 << 0;
const FLAG_ADDRESS: u8 = 1 << 1;
const FIXED_LEN: usize = 84;
const LONG_VALUE: u8 = u8::MAX;
const MAX_RECORD_LEN: usize = u32::MAX as usize;

#[derive(Debug, Clone, Copy)]
pub struct Record<'a> {
    id: &'a Id,
    pubkey: &'a Pubkey,
    created_at: u64,
    kind: u16,
    expiration: Option<u64>,
    address: Option<&'a Short>,
    tag_count: usize,
    tags: &'a [u8],
    json: &'a [u8],
}

impl<'a> Record<'a> {
    pub(crate) fn parse(bytes: &'a [u8]) -> Result<Self> {
        Self::split(bytes).ok_or(StoreError::Corrupt("malformed record header"))
    }

    fn split(bytes: &'a [u8]) -> Option<Self> {
        let (fixed, rest) = bytes.split_first_chunk::<FIXED_LEN>()?;
        let flags = fixed[1];
        if fixed[0] != FORMAT || flags & !(FLAG_EXPIRATION | FLAG_ADDRESS) != 0 {
            return None;
        }
        let (expiration, rest) = if flags & FLAG_EXPIRATION != 0 {
            let (value, rest) = rest.split_first_chunk::<8>()?;
            (Some(u64::from_be_bytes(*value)), rest)
        } else {
            (None, rest)
        };
        let (address, rest) = if flags & FLAG_ADDRESS != 0 {
            let (value, rest) = rest.split_first_chunk::<SHORT_LEN>()?;
            (Some(value), rest)
        } else {
            (None, rest)
        };
        let tags_len = usize::try_from(BigEndian::read_u32(&fixed[4..8])).ok()?;
        let (tags, json) = rest.split_at_checked(tags_len)?;
        Some(Self {
            id: fixed[16..48].try_into().ok()?,
            pubkey: fixed[48..80].try_into().ok()?,
            tag_count: usize::try_from(BigEndian::read_u32(&fixed[80..84])).ok()?,
            created_at: BigEndian::read_u64(&fixed[8..16]),
            kind: BigEndian::read_u16(&fixed[2..4]),
            expiration,
            address,
            tags,
            json,
        })
    }

    pub fn json(&self) -> &'a [u8] {
        self.json
    }

    pub fn expiration(&self) -> Option<u64> {
        self.expiration
    }

    pub fn is_expired(&self, now: u64) -> bool {
        self.expiration.is_some_and(|at| at <= now)
    }

    pub(crate) fn address(&self) -> Option<&'a Short> {
        self.address
    }

    pub(crate) fn tag_count(&self) -> usize {
        self.tag_count
    }

    pub(crate) fn check_tags(&self) -> Result<()> {
        const BROKEN: StoreError = StoreError::Corrupt("malformed record tags");
        let mut rest = self.tags;
        let mut count = 0;
        while !rest.is_empty() {
            rest = split_first_tag(rest).ok_or(BROKEN)?.rest;
            count += 1;
        }
        if count != self.tag_count {
            return Err(BROKEN);
        }
        Ok(())
    }

    pub fn matches(&self, filter: &Filter) -> Result<bool> {
        if !filter.tags.is_empty() {
            self.check_tags()?;
        }
        Ok(filter.matches(self))
    }
}

struct FirstTag<'a> {
    name: u8,
    value: &'a [u8],
    rest: &'a [u8],
}

fn split_first_tag(bytes: &[u8]) -> Option<FirstTag<'_>> {
    let (&[name, len], rest) = bytes.split_first_chunk::<2>()?;
    let (len, rest) = if len == LONG_VALUE {
        let (len, rest) = rest.split_first_chunk::<4>()?;
        (usize::try_from(u32::from_be_bytes(*len)).ok()?, rest)
    } else {
        (usize::from(len), rest)
    };
    let (value, rest) = rest.split_at_checked(len)?;
    Some(FirstTag { name, value, rest })
}

impl EventView for Record<'_> {
    fn id(&self) -> &Id {
        self.id
    }

    fn pubkey(&self) -> &Pubkey {
        self.pubkey
    }

    fn created_at(&self) -> u64 {
        self.created_at
    }

    fn kind(&self) -> u16 {
        self.kind
    }

    fn indexed_tags(&self) -> impl Iterator<Item = (u8, &[u8])> {
        let mut rest = self.tags;
        std::iter::from_fn(move || {
            let tag = split_first_tag(rest)?;
            rest = tag.rest;
            Some((tag.name, tag.value))
        })
    }
}

pub(crate) fn encode(
    out: &mut Vec<u8>,
    ev: &Event,
    address: Option<&Short>,
    expiration: Option<u64>,
    json: &[u8],
) -> Result<()> {
    let mut flags = 0;
    if expiration.is_some() {
        flags |= FLAG_EXPIRATION;
    }
    if address.is_some() {
        flags |= FLAG_ADDRESS;
    }

    out.clear();
    out.extend_from_slice(&[FORMAT, flags]);
    out.extend_from_slice(&ev.kind.to_be_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&ev.created_at.to_be_bytes());
    out.extend_from_slice(&ev.id);
    out.extend_from_slice(&ev.pubkey);
    out.extend_from_slice(&[0; 4]);
    if let Some(expiration) = expiration {
        out.extend_from_slice(&expiration.to_be_bytes());
    }
    if let Some(address) = address {
        out.extend_from_slice(address);
    }

    let tags_start = out.len();
    let mut tag_count = 0u32;
    for (name, value) in ev.indexed_tags() {
        tag_count = tag_count.checked_add(1).ok_or(StoreError::TooLarge)?;
        out.push(name);
        match u8::try_from(value.len()) {
            Ok(len) if len != LONG_VALUE => out.push(len),
            _ => {
                let len = u32::try_from(value.len()).map_err(|_| StoreError::TooLarge)?;
                out.push(LONG_VALUE);
                out.extend_from_slice(&len.to_be_bytes());
            }
        }
        out.extend_from_slice(value);
    }
    let tags_len = u32::try_from(out.len() - tags_start).map_err(|_| StoreError::TooLarge)?;
    BigEndian::write_u32(&mut out[4..8], tags_len);
    BigEndian::write_u32(&mut out[80..84], tag_count);

    if json.len() > MAX_RECORD_LEN.saturating_sub(out.len()) {
        return Err(StoreError::TooLarge);
    }
    out.extend_from_slice(json);
    Ok(())
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::keys::address_key;

    fn event(kind: u16, tags: Vec<Vec<String>>) -> Event {
        Event {
            id: [1; 32],
            pubkey: [2; 32],
            created_at: 1_700_000_000,
            kind,
            tags,
            content: String::new(),
            sig: [3; 64],
        }
    }

    fn encoded(ev: &Event, json: &[u8]) -> Vec<u8> {
        let mut out = vec![0xff; 3];
        let address = address_key(ev.kind, &ev.pubkey, ev.d_tag());
        encode(&mut out, ev, address.as_ref(), ev.expiration(), json).unwrap();
        out
    }

    fn strings(tag: &[&str]) -> Vec<String> {
        tag.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn シリアライズした内容をデコードできる() {
        let long = "x".repeat(255);
        let longer = "y".repeat(70_000);
        let ev = event(
            30023,
            vec![
                strings(&["d", "article"]),
                strings(&["expiration", "1700000100"]),
                strings(&["t", ""]),
                strings(&["t", &long[..254]]),
                strings(&["t", &long]),
                strings(&["t", &longer]),
            ],
        );
        let bytes = encoded(&ev, b"{json}");
        let rec = Record::parse(&bytes).unwrap();
        rec.check_tags().unwrap();
        assert_eq!(rec.id(), &ev.id);
        assert_eq!(rec.pubkey(), &ev.pubkey);
        assert_eq!(rec.created_at(), ev.created_at);
        assert_eq!(rec.kind(), ev.kind);
        assert_eq!(rec.expiration(), Some(1_700_000_100));
        assert!(rec.address().is_some());
        assert_eq!(rec.json(), b"{json}");
        assert!(rec.indexed_tags().eq(ev.indexed_tags()));
        assert_eq!(rec.tag_count(), ev.indexed_tags().count());
    }

    #[test]
    fn 期限時刻ちょうどは期限切れとして扱う() {
        let ev = event(1, vec![strings(&["expiration", "100"])]);
        let bytes = encoded(&ev, b"");
        let rec = Record::parse(&bytes).unwrap();
        assert!(!rec.is_expired(99));
        assert!(rec.is_expired(100));
        assert!(rec.is_expired(101));
    }

    #[test]
    fn 途中で切れたレコードはエラーになる() {
        let ev = event(
            30023,
            vec![strings(&["d", "x"]), strings(&["expiration", "9"])],
        );
        let bytes = encoded(&ev, b"");
        for len in 0..bytes.len() {
            assert!(Record::parse(&bytes[..len]).is_err(), "長さ {len}");
        }
        assert!(Record::parse(&bytes).is_ok());
    }

    #[test]
    fn 未知のバージョンとフラグはエラーになる() {
        let bytes = encoded(&event(1, vec![]), b"{}");
        for (at, value) in [(0, 0), (0, FORMAT + 1), (1, 0x80)] {
            let mut bad = bytes.clone();
            bad[at] = value;
            assert!(matches!(Record::parse(&bad), Err(StoreError::Corrupt(_))));
        }
    }

    #[test]
    fn タグ領域が破損していればエラーになる() {
        let mut bytes = encoded(&event(1, vec![strings(&["t", "abc"])]), b"{}");
        bytes[FIXED_LEN + 1] = 200;
        let rec = Record::parse(&bytes).unwrap();
        assert!(rec.check_tags().is_err());
        assert_eq!(rec.indexed_tags().count(), 0);
        let filter = Filter {
            tags: vec![sabotenic_proto::TagFilter {
                name: b't',
                values: vec![b"abc".to_vec()],
            }],
            ..Default::default()
        };
        assert!(rec.matches(&filter).is_err());
        assert!(rec.matches(&Filter::default()).unwrap());
    }

    proptest! {
        #[test]
        fn 任意のバイト列をデコードしてもパニックしない(
            mut bytes in proptest::collection::vec(any::<u8>(), 0..300),
            plausible in any::<bool>(),
        ) {
            if plausible && bytes.len() >= FIXED_LEN {
                bytes[0] = FORMAT;
                bytes[1] &= FLAG_EXPIRATION | FLAG_ADDRESS;
                bytes[4..7].fill(0);
            }
            if let Ok(rec) = Record::parse(&bytes) {
                let _ = rec.check_tags();
                let _ = rec.indexed_tags().count();
                let _ = rec.is_expired(0);
            }
        }
    }
}
