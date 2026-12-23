use std::collections::BTreeSet;
use std::fmt::{self, Debug, Formatter};
use std::net::IpAddr;

use crate::country::CountryCode;
use crate::error::DatabaseError;
use crate::fields::{Field, Section, Work};
use crate::metadata::{IpVersion, Metadata};
use crate::tree::{Destination, SEPARATOR_BYTES, Tree};

const MAX_STEPS_PER_LOOKUP: u32 = 1 << 16;
const MAX_STEPS_FOR_ALL_RECORDS: u32 = 1 << 28;
const BITS_BEFORE_IPV4: u32 = 96;

pub struct CountryDatabase<B> {
    bytes: B,
    metadata: Metadata,
    tree_len: usize,
    data_end: usize,
    ipv4_root: Destination,
}

#[derive(Clone, Copy)]
struct Parts<'a> {
    tree: Tree<'a>,
    data: Section<'a>,
}

impl<B: AsRef<[u8]>> CountryDatabase<B> {
    pub fn open(bytes: B) -> Result<Self, DatabaseError> {
        let (before_metadata, metadata) = Metadata::split_from(bytes.as_ref())?;
        let data_end = before_metadata.len();
        let tree_len = usize::try_from(metadata.node_count)
            .ok()
            .and_then(|nodes| nodes.checked_mul(metadata.record_size.node_bytes()))
            .filter(|tree_len| *tree_len <= data_end)
            .ok_or(DatabaseError::TreeTooShort)?;
        let has_separator = before_metadata
            .get(tree_len..)
            .is_some_and(|rest| rest.starts_with(&[0; SEPARATOR_BYTES]));
        if !has_separator {
            return Err(DatabaseError::MissingSeparator);
        }
        let mut database = Self {
            bytes,
            metadata,
            tree_len,
            data_end,
            ipv4_root: Destination::Nothing,
        };
        let tree = database.parts()?.tree;
        let bits_before_ipv4 = match metadata.ip_version {
            IpVersion::V4 => 0,
            IpVersion::V6 => BITS_BEFORE_IPV4,
        };
        database.ipv4_root = tree.walk(tree.root()?, 0, bits_before_ipv4)?;
        Ok(database)
    }

    pub fn build_epoch(&self) -> u64 {
        self.metadata.build_epoch
    }

    pub fn country(&self, address: IpAddr) -> Result<Option<CountryCode>, DatabaseError> {
        let Parts { tree, data } = self.parts()?;
        let destination = match (address.to_canonical(), self.metadata.ip_version) {
            (IpAddr::V4(address), _) => {
                tree.walk(self.ipv4_root, u128::from(address.to_bits()), u32::BITS)?
            }
            (IpAddr::V6(address), IpVersion::V6) => {
                tree.walk(tree.root()?, address.to_bits(), u128::BITS)?
            }
            (IpAddr::V6(_), IpVersion::V4) => Destination::Nothing,
        };
        match destination {
            Destination::Data(offset) => {
                country_at(data, offset, &mut Work::at_most(MAX_STEPS_PER_LOOKUP))
            }
            Destination::Nothing => Ok(None),
            Destination::Node(_) => Err(DatabaseError::TreeTooDeep),
        }
    }

    pub fn countries(&self) -> Result<BTreeSet<CountryCode>, DatabaseError> {
        let Parts { tree, data } = self.parts()?;
        let mut work = Work::at_most(MAX_STEPS_FOR_ALL_RECORDS);
        let mut read = OffsetSet::up_to(tree.data_len);
        let mut countries = BTreeSet::new();
        for node in 0..tree.node_count {
            for is_right in [false, true] {
                if let Destination::Data(offset) = tree.child(node, is_right)?
                    && read.insert(offset)
                {
                    countries.extend(country_at(data, offset, &mut work)?);
                }
            }
        }
        Ok(countries)
    }

    fn parts(&self) -> Result<Parts<'_>, DatabaseError> {
        let (nodes, rest) = self
            .bytes
            .as_ref()
            .get(..self.data_end)
            .and_then(|bytes| bytes.split_at_checked(self.tree_len))
            .ok_or(DatabaseError::TreeTooShort)?;
        let (_, data) = rest
            .split_at_checked(SEPARATOR_BYTES)
            .ok_or(DatabaseError::MissingSeparator)?;
        Ok(Parts {
            tree: Tree {
                nodes,
                node_count: self.metadata.node_count,
                record_size: self.metadata.record_size,
                data_len: data.len(),
            },
            data: Section::new(data),
        })
    }
}

impl<B> Debug for CountryDatabase<B> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("CountryDatabase")
            .field("metadata", &self.metadata)
            .finish_non_exhaustive()
    }
}

fn country_at(
    data: Section<'_>,
    offset: usize,
    work: &mut Work,
) -> Result<Option<CountryCode>, DatabaseError> {
    let Some(country) = data.find(offset, b"country", work)? else {
        return Ok(None);
    };
    let Some(iso_code) = data.find(country, b"iso_code", work)? else {
        return Ok(None);
    };
    match data.resolve(iso_code, work)? {
        (Field::Text(letters), _) => Ok(CountryCode::from_letters(letters)),
        _ => Err(DatabaseError::UnexpectedType),
    }
}

struct OffsetSet {
    words: Vec<u64>,
}

impl OffsetSet {
    fn up_to(len: usize) -> Self {
        Self {
            words: vec![0; len.div_ceil(64)],
        }
    }

    fn insert(&mut self, offset: usize) -> bool {
        let Some(word) = self.words.get_mut(offset / 64) else {
            return false;
        };
        let bit = 1 << (offset % 64);
        let is_new = *word & bit == 0;
        *word |= bit;
        is_new
    }
}
