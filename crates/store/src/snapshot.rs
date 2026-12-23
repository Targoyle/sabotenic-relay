use std::ops::{Bound, Range};

use heed::{RoTxn, WithoutTls};

use crate::Result;
use crate::StoreError;
use crate::keys::Slot;
use crate::record::Record;
use crate::store::{Dbs, Store, read_next_serial};

pub struct Snapshot<'s> {
    dbs: &'s Dbs,
    txn: RoTxn<'s, WithoutTls>,
    has_removing: bool,
}

impl std::fmt::Debug for Snapshot<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Snapshot")
            .field("has_removing", &self.has_removing)
            .finish_non_exhaustive()
    }
}

impl Store {
    pub fn snapshot(&self) -> Result<Snapshot<'_>> {
        let txn = self.env.read_txn()?;
        Ok(Snapshot {
            dbs: &self.dbs,
            has_removing: !self.dbs.removing.is_empty(&txn)?,
            txn,
        })
    }
}

impl Snapshot<'_> {
    pub fn next_serial(&self) -> Result<u64> {
        read_next_serial(self.dbs, &self.txn)
    }

    pub fn serials(&self, range: Range<u64>) -> Result<impl Iterator<Item = Result<u64>>> {
        let (start, end) = (range.start.to_be_bytes(), range.end.to_be_bytes());
        let keys = (Bound::Included(&start[..]), Bound::Excluded(&end[..]));
        let entries = (range.start < range.end)
            .then(|| self.dbs.events.range(&self.txn, &keys))
            .transpose()?;
        Ok(entries.into_iter().flatten().map(|entry| {
            let (key, _) = entry?;
            key.try_into()
                .map(u64::from_be_bytes)
                .map_err(|_| StoreError::Corrupt("wrong length of a record key"))
        }))
    }

    pub fn contains(&self, serial: u64) -> Result<bool> {
        if self.is_removed(serial, false)? || self.is_removed(serial, true)? {
            return Ok(false);
        }
        let key = Slot::new(serial, false).serial_key();
        Ok(self.dbs.events.get(&self.txn, &key)?.is_some())
    }

    pub fn record(&self, serial: u64) -> Result<Option<Record<'_>>> {
        let key = Slot::new(serial, false).serial_key();
        let Some(bytes) = self.dbs.events.get(&self.txn, &key)? else {
            return Ok(None);
        };
        let record = Record::parse(bytes)?;
        let is_removed = self.is_removed(serial, record.expiration().is_some())?;
        Ok((!is_removed).then_some(record))
    }

    fn is_removed(&self, serial: u64, expires: bool) -> Result<bool> {
        Ok(self.has_removing && self.dbs.is_removed(&self.txn, Slot::new(serial, expires))?)
    }
}
