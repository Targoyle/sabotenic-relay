use std::collections::BTreeSet;

use crate::ban::BanErasure;
use crate::cleanup::parse_progress;
use crate::keys::{Index, MARK_KEY_LEN, Mark, Slot, index_entries};
use crate::record::Record;
use crate::store::{Store, read_next_serial};
use crate::vanish::verify_vanish_marks;
use crate::{Result, StoreError};

impl Store {
    pub fn verify(&self) -> Result<()> {
        let txn = self.env.read_txn()?;
        read_next_serial(&self.dbs, &txn)?;

        let mut expected = [0u64; Index::ALL.len()];
        let mut removing = 0;
        for entry in self.dbs.events.iter(&txn)? {
            let (key, bytes) = entry?;
            let serial = key
                .try_into()
                .map(u64::from_be_bytes)
                .map_err(|_| StoreError::Corrupt("wrong length of a record key"))?;
            let rec = Record::parse(bytes)?;
            rec.check_tags()?;

            let slot = Slot::new(serial, rec.expiration().is_some());
            let entries_done = match self.dbs.removing.get(&txn, &slot.to_bytes())? {
                Some(bytes) => {
                    removing += 1;
                    Some(parse_progress(bytes).ok_or(StoreError::Corrupt(
                        "wrong length of a removal progress value",
                    ))?)
                }
                None => None,
            };

            let mut seen = BTreeSet::new();
            for entry in index_entries(&rec, rec.address(), rec.expiration(), slot)
                .skip(entries_done.unwrap_or(0))
            {
                let key = entry.key.as_slice();
                if self.dbs.index(entry.index).get(&txn, key)? == Some(entry.value()) {
                    if seen.insert((entry.index, key.to_vec())) {
                        expected[entry.index as usize] += 1;
                    }
                } else if entries_done.is_none() {
                    return Err(StoreError::Corrupt("missing index entry for a record"));
                }
            }
        }
        for index in Index::ALL {
            if self.dbs.index(index).len(&txn)? != expected[index as usize] {
                return Err(StoreError::Corrupt("leftover index entry without a record"));
            }
        }
        if self.dbs.removing.len(&txn)? != removing {
            return Err(StoreError::Corrupt(
                "leftover scheduled removal without a record",
            ));
        }

        for entry in self.dbs.deleted.iter(&txn)? {
            let (key, value) = entry?;
            if key.len() != MARK_KEY_LEN || Mark::parse(value).is_none() {
                return Err(StoreError::Corrupt("malformed deletion mark"));
            }
        }
        for entry in self.dbs.erasing_banned.iter(&txn)? {
            let (key, value) = entry?;
            BanErasure::read(key, value)
                .ok_or(StoreError::Corrupt("malformed erasure of a banned author"))?;
        }
        verify_vanish_marks(&self.dbs, &txn)
    }
}
