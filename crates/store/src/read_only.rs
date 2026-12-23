use std::collections::BTreeMap;
use std::path::Path;

use heed::types::Bytes;
use heed::{CommitOrAbort, Env, WithoutTls};

use crate::export::Export;
use crate::query::Progress;
use crate::record::Record;
use crate::snapshot::Snapshot;
use crate::store::{
    Access, Db, Dbs, META_SCHEMA, Stats, Store, StoreOptions, check_schema_version, open_env,
};
use crate::writer_lock::lock_for_writing;
use crate::{Result, StoreError};

const DATA_FILE: &str = "data.mdb";
const CAN_READ_WHILE_ANOTHER_PROCESS_WRITES: bool = !cfg!(windows);

#[derive(Debug, Clone)]
pub struct ReadOnlyStore(Store);

impl ReadOnlyStore {
    pub fn open(path: impl AsRef<Path>, options: &StoreOptions) -> Result<Self> {
        let path = path.as_ref();
        if !path.join(DATA_FILE).try_exists()? {
            return Err(StoreError::NotFound);
        }
        let writer_lock = (!CAN_READ_WHILE_ANOTHER_PROCESS_WRITES)
            .then(|| lock_for_writing(path))
            .transpose()?;
        let env = open_env(path, options, Access::ReadOnly)?;
        env.clear_stale_readers()?;
        let dbs = Dbs::from_names(|name| open_existing(&env, name))?;
        check_schema(&env, &dbs)?;
        Store::assemble(env, dbs, options, writer_lock).map(Self)
    }

    pub fn snapshot(&self) -> Result<Snapshot<'_>> {
        self.0.snapshot()
    }

    pub fn export_step(
        &self,
        export: &mut Export,
        now: u64,
        budget: usize,
        sink: impl FnMut(&Record<'_>),
    ) -> Result<Progress> {
        self.0.export_step(export, now, budget, sink)
    }

    pub fn stats(&self) -> Result<Stats> {
        self.0.stats()
    }

    pub fn kind_counts(&self) -> Result<BTreeMap<u16, u64>> {
        self.0.kind_counts()
    }

    pub fn verify(&self) -> Result<()> {
        self.0.verify()
    }
}

fn open_existing(env: &Env<WithoutTls>, name: &'static str) -> Result<Db> {
    let opened = env.open_databases_and_commit(env.read_txn()?, |opener, txn| -> Result<_> {
        Ok(
            match opener.open_database::<Bytes, Bytes>(txn, Some(name))? {
                Some(db) => CommitOrAbort::Commit(db),
                None => CommitOrAbort::Abort(()),
            },
        )
    })?;
    opened.commit().ok_or(StoreError::MissingTable(name))
}

fn check_schema(env: &Env<WithoutTls>, dbs: &Dbs) -> Result<()> {
    let txn = env.read_txn()?;
    let version = dbs.meta.get(&txn, META_SCHEMA)?;
    check_schema_version(version.ok_or(StoreError::Corrupt("missing schema version"))?)
}
