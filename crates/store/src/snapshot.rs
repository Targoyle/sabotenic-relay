use std::ops::{Bound, Range};
use std::sync::Arc;

use heed::{RoTxn, WithoutTls};
use sabotenic_proto::Pubkey;

use crate::Result;
use crate::StoreError;
use crate::judge::Stored;
use crate::keys::{SHORT_LEN, Slot};
use crate::record::Record;
use crate::store::{Dbs, FIRST_SERIAL, Store, read_next_serial};
use crate::vanish::{ErasingKeys, vanished_until};

pub struct Snapshot<'s> {
    dbs: &'s Dbs,
    txn: RoTxn<'s, WithoutTls>,
    has_removing: bool,
    erasing: Option<Arc<ErasingKeys>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LedgerRow<'a> {
    pub topic: &'a [u8],
    pub name: &'a [u8],
    pub value: &'a [u8],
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
        let (erasing, txn) = self.begin_reading()?;
        Ok(Snapshot {
            dbs: &self.dbs,
            has_removing: !self.dbs.removing.is_empty(&txn)?,
            erasing,
            txn,
        })
    }
}

impl Snapshot<'_> {
    pub fn next_serial(&self) -> Result<u64> {
        read_next_serial(self.dbs, &self.txn)
    }

    pub fn removed_so_far(&self) -> Result<u64> {
        let ever_stored = self.next_serial()?.saturating_sub(FIRST_SERIAL);
        Ok(ever_stored.saturating_sub(self.dbs.events.len(&self.txn)?))
    }

    pub fn serials(&self, range: Range<u64>) -> Result<impl Iterator<Item = Result<u64>>> {
        let (start, end) = (range.start.to_be_bytes(), range.end.to_be_bytes());
        let keys = (Bound::Included(&start[..]), Bound::Excluded(&end[..]));
        let entries = (range.start < range.end)
            .then(|| self.dbs.events.range(&self.txn, &keys))
            .transpose()?;
        Ok(entries.into_iter().flatten().map(|entry| {
            let (key, _) = entry?;
            parse_serial(key)
        }))
    }

    pub fn contains(&self, serial: u64) -> Result<bool> {
        if self.is_removed(serial, false)? || self.is_removed(serial, true)? {
            return Ok(false);
        }
        let slot = Slot::new(serial, false);
        if let Some(erasing) = &self.erasing
            && erasing.hides_slot(self.dbs, &self.txn, slot)?
        {
            return Ok(false);
        }
        Ok(self
            .dbs
            .events
            .get(&self.txn, &slot.serial_key())?
            .is_some())
    }

    pub fn record(&self, serial: u64) -> Result<Option<Record<'_>>> {
        let key = Slot::new(serial, false).serial_key();
        let Some(bytes) = self.dbs.events.get(&self.txn, &key)? else {
            return Ok(None);
        };
        let record = Record::parse(bytes)?;
        let is_erased = |keys: &Arc<ErasingKeys>| keys.hides(&record, Slot::new(serial, false));
        let is_gone = self.is_removed(serial, record.expiration().is_some())?
            || self.erasing.as_ref().is_some_and(is_erased);
        Ok((!is_gone).then_some(record))
    }

    pub fn ledger(&self) -> Result<impl Iterator<Item = Result<LedgerRow<'_>>>> {
        Ok(self.dbs.ledger.iter(&self.txn)?.map(|entry| {
            let (key, value) = entry?;
            let (topic, name) = key
                .split_at_checked(SHORT_LEN)
                .ok_or(StoreError::Corrupt("wrong length of a ledger key"))?;
            Ok(LedgerRow { topic, name, value })
        }))
    }

    pub fn vanished_until(&self, pubkey: &Pubkey) -> Result<Option<u64>> {
        vanished_until(self.dbs, &self.txn, pubkey)
    }

    pub fn stored(&self) -> Stored<'_, '_> {
        Stored {
            dbs: self.dbs,
            txn: &self.txn,
        }
    }

    fn is_removed(&self, serial: u64, expires: bool) -> Result<bool> {
        Ok(self.has_removing && self.dbs.is_removed(&self.txn, Slot::new(serial, expires))?)
    }
}

fn parse_serial(key: &[u8]) -> Result<u64> {
    key.try_into()
        .map(u64::from_be_bytes)
        .map_err(|_| StoreError::Corrupt("wrong length of a record key"))
}
