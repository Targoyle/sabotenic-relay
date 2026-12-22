use std::collections::BTreeSet;

use crate::keys::{Index, Slot, for_each_index_entry};
use crate::record::Record;
use crate::store::{Store, read_next_serial};
use crate::{Result, StoreError};

impl Store {
    pub fn verify(&self) -> Result<()> {
        let txn = self.env.read_txn()?;
        read_next_serial(&self.dbs, &txn)?;

        let mut expected = [0u64; Index::ALL.len()];
        for entry in self.dbs.events.iter(&txn)? {
            let (key, bytes) = entry?;
            let serial = key
                .try_into()
                .map(u64::from_be_bytes)
                .map_err(|_| StoreError::Corrupt("本体のキーの長さが合わない"))?;
            let rec = Record::parse(bytes)?;
            rec.check_tags()?;

            let mut seen = BTreeSet::new();
            for_each_index_entry(
                &rec,
                rec.address(),
                rec.expiration(),
                Slot::new(serial, rec.expiration().is_some()),
                |index, key, value| {
                    if self.dbs.index(index).get(&txn, key)? != Some(value) {
                        return Err(StoreError::Corrupt("記録に対応する索引の項目が無い"));
                    }
                    if seen.insert((index, key.to_vec())) {
                        expected[index as usize] += 1;
                    }
                    Ok(())
                },
            )?;
        }
        for index in Index::ALL {
            if self.dbs.index(index).len(&txn)? != expected[index as usize] {
                return Err(StoreError::Corrupt("記録の無い索引の項目が残っている"));
            }
        }
        Ok(())
    }
}
