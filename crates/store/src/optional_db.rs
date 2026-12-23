use heed::{RoTxn, RwTxn};

use crate::store::Db;
use crate::{Result, StoreError};

type Entry<'t> = (&'t [u8], &'t [u8]);

#[derive(Debug, Clone, Copy)]
pub(crate) struct OptionalDb {
    name: &'static str,
    db: Option<Db>,
}

impl OptionalDb {
    pub(crate) fn new(name: &'static str, db: Option<Db>) -> Self {
        Self { name, db }
    }

    pub(crate) fn db(self) -> Option<Db> {
        self.db
    }

    pub(crate) fn get<'t>(self, txn: &'t RoTxn<'_>, key: &[u8]) -> Result<Option<&'t [u8]>> {
        match self.db {
            Some(db) => Ok(db.get(txn, key)?),
            None => Ok(None),
        }
    }

    pub(crate) fn first<'t>(self, txn: &'t RoTxn<'_>) -> Result<Option<Entry<'t>>> {
        match self.db {
            Some(db) => Ok(db.first(txn)?),
            None => Ok(None),
        }
    }

    pub(crate) fn iter<'t>(
        self,
        txn: &'t RoTxn<'_>,
    ) -> Result<impl Iterator<Item = heed::Result<Entry<'t>>>> {
        let entries = self.db.map(|db| db.iter(txn)).transpose()?;
        Ok(entries.into_iter().flatten())
    }

    pub(crate) fn prefix_iter<'t>(
        self,
        txn: &'t RoTxn<'_>,
        prefix: &[u8],
    ) -> Result<impl Iterator<Item = heed::Result<Entry<'t>>>> {
        let db = self.db;
        let entries = db.map(|db| db.prefix_iter(txn, prefix)).transpose()?;
        Ok(entries.into_iter().flatten())
    }

    pub(crate) fn len(self, txn: &RoTxn<'_>) -> Result<u64> {
        match self.db {
            Some(db) => Ok(db.len(txn)?),
            None => Ok(0),
        }
    }

    pub(crate) fn is_empty(self, txn: &RoTxn<'_>) -> Result<bool> {
        Ok(self.len(txn)? == 0)
    }

    pub(crate) fn put(self, txn: &mut RwTxn<'_>, key: &[u8], value: &[u8]) -> Result<()> {
        Ok(self.existing()?.put(txn, key, value)?)
    }

    pub(crate) fn delete(self, txn: &mut RwTxn<'_>, key: &[u8]) -> Result<bool> {
        Ok(self.existing()?.delete(txn, key)?)
    }

    fn existing(self) -> Result<Db> {
        self.db.ok_or(StoreError::MissingTable(self.name))
    }
}
