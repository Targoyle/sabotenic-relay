use std::collections::BTreeMap;

use crate::keys::{Index, Prefix, Tail};
use crate::store::Store;
use crate::{Result, StoreError};

impl Store {
    pub fn kind_counts(&self) -> Result<BTreeMap<u16, u64>> {
        let (erasing, txn) = self.begin_reading()?;
        let has_removing = !self.dbs.removing.is_empty(&txn)?;
        let mut counts = BTreeMap::new();
        for entry in self.dbs.index(Index::Kind).iter(&txn)? {
            let (key, _) = entry?;
            let (kind, tail) =
                split_key(key).ok_or(StoreError::Corrupt("wrong length of an index key"))?;
            if has_removing && self.dbs.is_removed(&txn, tail.slot)? {
                continue;
            }
            if let Some(erasing) = &erasing
                && erasing.hides_slot(&self.dbs, &txn, tail.slot)?
            {
                continue;
            }
            *counts.entry(kind).or_default() += 1;
        }
        Ok(counts)
    }
}

fn split_key(key: &[u8]) -> Option<(u16, Tail)> {
    let kind = u16::from_be_bytes(*key.first_chunk()?);
    Some((kind, Tail::parse(key, Prefix::kind(kind).len())?))
}
