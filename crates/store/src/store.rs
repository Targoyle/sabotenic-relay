use std::convert::Infallible;
use std::path::Path;
use std::sync::Arc;

use heed::types::Bytes;
use heed::{
    CommitOrAbort, DatabaseOpener, DatabaseStat, Env, EnvFlags, EnvOpenOptions, RoTxn, RwTxn,
    WithoutTls,
};
use sabotenic_proto::Id;

use crate::keys::{Index, Slot, short};
use crate::optional_db::OptionalDb;
use crate::vanish::{ErasingKeys, SharedErasingKeys};
use crate::writer_lock::{WriterLock, lock_for_writing};
use crate::{Result, StoreError};

pub(crate) const SCHEMA_VERSION: u32 = 2;

pub(crate) const META_SCHEMA: &[u8] = b"schema";
pub(crate) const META_NEXT_SERIAL: &[u8] = b"next_serial";
pub(crate) const FIRST_SERIAL: u64 = 1;

pub(crate) const BYTES_PER_UNIT: usize = 4096;

const MAP_SIZE_UNIT: usize = 64 * 1024;
const RESERVED_FRACTION: usize = 8;
const MIN_RESERVED_SIZE: usize = 256 * 1024;
const MAX_DEFAULT_RESERVED_SIZE: usize = 512 * 1024 * 1024;
const DEFAULT_MAX_DELETION_MARKS: u64 = 1_000_000;
const DEFAULT_MAX_VANISH_MARKS: u64 = 100_000;
const DEFAULT_MAX_VANISHED_WRAPS: u64 = 1_000_000;

const MAX_DATABASES: u32 = 32;
const NAMED_DATABASES: usize = 17;

const _: () = assert!(
    NAMED_DATABASES <= MAX_DATABASES as usize,
    "MAX_DATABASES is too small to open every database"
);

pub(crate) type Db = heed::Database<'static, Bytes, Bytes>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Durability {
    #[default]
    Full,
    DeferMeta,
    None,
}

#[derive(Debug, Clone)]
pub struct StoreOptions {
    pub map_size: usize,
    pub reserved_size: usize,
    pub max_deletion_marks: u64,
    pub max_vanish_marks: u64,
    pub max_vanished_wraps: u64,
    pub max_cleaning_while_writing: usize,
    pub max_readers: u32,
    pub durability: Durability,
    pub read_ahead: bool,
    pub apply_deletion_requests: bool,
    pub apply_expirations: bool,
    pub kinds_kept_by_authors_requests: &'static [u16],
}

impl StoreOptions {
    pub fn new(map_size: usize) -> Self {
        Self {
            map_size,
            reserved_size: (map_size / RESERVED_FRACTION).min(MAX_DEFAULT_RESERVED_SIZE),
            max_deletion_marks: DEFAULT_MAX_DELETION_MARKS,
            max_vanish_marks: DEFAULT_MAX_VANISH_MARKS,
            max_vanished_wraps: DEFAULT_MAX_VANISHED_WRAPS,
            max_cleaning_while_writing: usize::MAX,
            max_readers: 126,
            durability: Durability::default(),
            read_ahead: true,
            apply_deletion_requests: true,
            apply_expirations: true,
            kinds_kept_by_authors_requests: &[],
        }
    }
}

#[derive(Debug, Clone)]
pub struct Store {
    pub(crate) env: Env<WithoutTls>,
    pub(crate) dbs: Dbs,
    pub(crate) limits: Limits,
    pub(crate) erasing: Arc<SharedErasingKeys>,
    pub(crate) rules: Rules,
    access: Access,
    _writer_lock: Option<Arc<WriterLock>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Access {
    Write,
    ReadOnly,
}

pub(crate) type Reading<'s> = (Option<Arc<ErasingKeys>>, RoTxn<'s, WithoutTls>);

#[derive(Debug, Clone, Copy)]
pub(crate) struct Rules {
    pub(crate) apply_deletion_requests: bool,
    pub(crate) apply_expirations: bool,
    pub(crate) kinds_kept_by_authors_requests: &'static [u16],
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    pub(crate) save_pages: u64,
    pub(crate) deletion_request_pages: u64,
    pub(crate) deletion_marks: u64,
    pub(crate) vanish_marks: u64,
    pub(crate) vanished_wraps: u64,
    pub(crate) cleaning_while_writing: usize,
}

impl Limits {
    fn new(options: &StoreOptions, map_size: usize, page_size: u32) -> Self {
        let pages = |bytes: usize| bytes as u64 / u64::from(page_size.max(1));
        let reserved = options.reserved_size.max(MIN_RESERVED_SIZE);
        Self {
            save_pages: pages(map_size.saturating_sub(reserved)),
            deletion_request_pages: pages(map_size.saturating_sub(reserved / 2)),
            deletion_marks: options.max_deletion_marks,
            vanish_marks: options.max_vanish_marks,
            vanished_wraps: options.max_vanished_wraps,
            cleaning_while_writing: options.max_cleaning_while_writing,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Dbs {
    pub(crate) meta: Db,
    pub(crate) events: Db,
    pub(crate) deleted: Db,
    pub(crate) removing: Db,
    pub(crate) vanished: OptionalDb,
    pub(crate) vanishing: OptionalDb,
    pub(crate) vanished_wraps: OptionalDb,
    pub(crate) erasing_banned: OptionalDb,
    pub(crate) ledger: OptionalDb,
    by_id: Db,
    by_time: Db,
    by_author: Db,
    by_author_kind: Db,
    by_kind: Db,
    by_tag: Db,
    by_replaceable: Db,
    by_expiration: Db,
}

impl Dbs {
    pub(crate) fn from_names(find: impl Fn(&'static str) -> Result<Option<Db>>) -> Result<Self> {
        let open = |name| find(name)?.ok_or(StoreError::MissingTable(name));
        let open_if_any = |name| find(name).map(|db| OptionalDb::new(name, db));
        Ok(Self {
            meta: open("meta")?,
            events: open("events")?,
            deleted: open("deleted")?,
            removing: open("removing")?,
            vanished: open_if_any("vanished")?,
            vanishing: open_if_any("vanishing")?,
            vanished_wraps: open_if_any("vanished_wraps")?,
            erasing_banned: open_if_any("erasing_banned")?,
            ledger: open_if_any("ledger")?,
            by_id: open("by_id")?,
            by_time: open("by_time")?,
            by_author: open("by_author")?,
            by_author_kind: open("by_author_kind")?,
            by_kind: open("by_kind")?,
            by_tag: open("by_tag")?,
            by_replaceable: open("by_replaceable")?,
            by_expiration: open("by_expiration")?,
        })
    }

    pub(crate) fn index(&self, index: Index) -> Db {
        match index {
            Index::Id => self.by_id,
            Index::Time => self.by_time,
            Index::Author => self.by_author,
            Index::AuthorKind => self.by_author_kind,
            Index::Kind => self.by_kind,
            Index::Tag => self.by_tag,
            Index::Replaceable => self.by_replaceable,
            Index::Expiration => self.by_expiration,
        }
    }

    pub(crate) fn is_removed(&self, txn: &RoTxn<'_>, slot: Slot) -> Result<bool> {
        Ok(self.removing.get(txn, &slot.to_bytes())?.is_some())
    }

    pub(crate) fn used_pages(&self, txn: &RoTxn<'_>) -> Result<u64> {
        let mut existing = self.named().into_iter().filter_map(|(_, db)| db);
        existing.try_fold(0, |total, db| Ok(total + pages(&db.stat(txn)?)))
    }

    fn named(&self) -> [(&'static str, Option<Db>); NAMED_DATABASES] {
        [
            ("meta", Some(self.meta)),
            ("events", Some(self.events)),
            ("deleted", Some(self.deleted)),
            ("removing", Some(self.removing)),
            ("vanished", self.vanished.db()),
            ("vanishing", self.vanishing.db()),
            ("vanished_wraps", self.vanished_wraps.db()),
            ("erasing_banned", self.erasing_banned.db()),
            ("ledger", self.ledger.db()),
            ("by_id", Some(self.by_id)),
            ("by_time", Some(self.by_time)),
            ("by_author", Some(self.by_author)),
            ("by_author_kind", Some(self.by_author_kind)),
            ("by_kind", Some(self.by_kind)),
            ("by_tag", Some(self.by_tag)),
            ("by_replaceable", Some(self.by_replaceable)),
            ("by_expiration", Some(self.by_expiration)),
        ]
    }
}

fn pages(stat: &DatabaseStat) -> u64 {
    stat.branch_pages as u64 + stat.leaf_pages as u64 + stat.overflow_pages as u64
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stats {
    pub events: u64,
    pub removing: u64,
    pub deletion_marks: u64,
    pub vanish_marks: u64,
    pub vanishing: u64,
    pub vanished_wraps: u64,
    pub erasing_banned: u64,
    pub map_size: u64,
    pub save_limit_bytes: u64,
    pub file_bytes: u64,
    pub used_bytes: u64,
    pub peak_readers: u32,
    pub max_readers: u32,
    pub databases: Vec<DatabaseStats>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatabaseStats {
    pub name: &'static str,
    pub entries: u64,
    pub bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Space {
    pub used_bytes: u64,
    pub save_limit_bytes: u64,
    pub deletion_request_limit_bytes: u64,
}

impl Space {
    pub fn left_bytes(self) -> u64 {
        self.save_limit_bytes.saturating_sub(self.used_bytes)
    }

    pub fn left_for_deletion_requests_bytes(self) -> u64 {
        self.deletion_request_limit_bytes
            .saturating_sub(self.used_bytes)
    }
}

impl Store {
    pub fn open(path: impl AsRef<Path>, options: &StoreOptions) -> Result<Self> {
        std::fs::create_dir_all(&path)?;
        let writer_lock = lock_for_writing(path.as_ref())?;
        let env = open_env(path.as_ref(), options, Access::Write)?;
        env.clear_stale_readers()?;

        let opened = env.create_databases_and_commit(
            env.write_txn()?,
            |opener, txn| -> Result<CommitOrAbort<_, Infallible>> {
                let meta = open_db(opener, txn, "meta")?;
                let events = open_db(opener, txn, "events")?;
                check_schema(txn, meta, events)?;
                Ok(CommitOrAbort::Commit([
                    meta,
                    events,
                    open_db(opener, txn, "deleted")?,
                    open_db(opener, txn, "removing")?,
                    open_db(opener, txn, "vanished")?,
                    open_db(opener, txn, "vanishing")?,
                    open_db(opener, txn, "vanished_wraps")?,
                    open_db(opener, txn, "erasing_banned")?,
                    open_db(opener, txn, "ledger")?,
                    open_db(opener, txn, "by_id")?,
                    open_db(opener, txn, "by_time")?,
                    open_db(opener, txn, "by_author")?,
                    open_db(opener, txn, "by_author_kind")?,
                    open_db(opener, txn, "by_kind")?,
                    open_db(opener, txn, "by_tag")?,
                    open_db(opener, txn, "by_replaceable")?,
                    open_db(opener, txn, "by_expiration")?,
                ]))
            },
        )?;
        let CommitOrAbort::Commit(
            [
                meta,
                events,
                deleted,
                removing,
                vanished,
                vanishing,
                vanished_wraps,
                erasing_banned,
                ledger,
                by_id,
                by_time,
                by_author,
                by_author_kind,
                by_kind,
                by_tag,
                by_replaceable,
                by_expiration,
            ],
        ) = opened;
        let dbs = Dbs {
            meta,
            events,
            deleted,
            removing,
            vanished: OptionalDb::new("vanished", Some(vanished)),
            vanishing: OptionalDb::new("vanishing", Some(vanishing)),
            vanished_wraps: OptionalDb::new("vanished_wraps", Some(vanished_wraps)),
            erasing_banned: OptionalDb::new("erasing_banned", Some(erasing_banned)),
            ledger: OptionalDb::new("ledger", Some(ledger)),
            by_id,
            by_time,
            by_author,
            by_author_kind,
            by_kind,
            by_tag,
            by_replaceable,
            by_expiration,
        };
        Self::assemble(env, dbs, options, Access::Write, Some(writer_lock))
    }

    pub(crate) fn assemble(
        env: Env<WithoutTls>,
        dbs: Dbs,
        options: &StoreOptions,
        access: Access,
        writer_lock: Option<WriterLock>,
    ) -> Result<Self> {
        let (page_size, erasing) = {
            let txn = env.read_txn()?;
            (
                dbs.meta.stat(&txn)?.page_size,
                SharedErasingKeys::load(&dbs, &txn)?,
            )
        };
        let limits = Limits::new(options, env.info().map_size, page_size);
        let rules = Rules {
            apply_deletion_requests: options.apply_deletion_requests,
            apply_expirations: options.apply_expirations,
            kinds_kept_by_authors_requests: options.kinds_kept_by_authors_requests,
        };
        Ok(Self {
            env,
            dbs,
            limits,
            erasing: Arc::new(erasing),
            rules,
            access,
            _writer_lock: writer_lock.map(Arc::new),
        })
    }

    pub(crate) fn begin_reading(&self) -> Result<Reading<'_>> {
        if self.access == Access::ReadOnly {
            let txn = self.env.read_txn()?;
            return Ok((ErasingKeys::load_if_any(&self.dbs, &txn)?, txn));
        }
        let erasing = self.erasing.current();
        Ok((erasing, self.env.read_txn()?))
    }

    pub fn contains(&self, id: &Id) -> Result<bool> {
        let (erasing, txn) = self.begin_reading()?;
        let Some(bytes) = self.dbs.index(Index::Id).get(&txn, &short(id))? else {
            return Ok(false);
        };
        let slot = parse_slot(bytes)?;
        match erasing {
            Some(erasing) => Ok(!erasing.hides_slot(&self.dbs, &txn, slot)?),
            None => Ok(true),
        }
    }

    pub fn stats(&self) -> Result<Stats> {
        let txn = self.env.read_txn()?;
        let info = self.env.info();
        let page_size = u64::from(self.dbs.events.stat(&txn)?.page_size);
        let mut databases = Vec::new();
        for (name, db) in self.dbs.named() {
            let stat = db.map(|db| db.stat(&txn)).transpose()?;
            databases.push(DatabaseStats {
                name,
                entries: stat.as_ref().map_or(0, |stat| stat.entries as u64),
                bytes: stat.as_ref().map_or(0, pages) * page_size,
            });
        }
        let removing = self.dbs.removing.len(&txn)?;
        Ok(Stats {
            events: self.dbs.events.len(&txn)?.saturating_sub(removing),
            removing,
            deletion_marks: self.dbs.deleted.len(&txn)?,
            vanish_marks: self.dbs.vanished.len(&txn)?,
            vanishing: self.dbs.vanishing.len(&txn)?,
            vanished_wraps: self.dbs.vanished_wraps.len(&txn)?,
            erasing_banned: self.dbs.erasing_banned.len(&txn)?,
            map_size: info.map_size as u64,
            save_limit_bytes: self.limits.save_pages * page_size,
            file_bytes: (info.last_page_number as u64 + 1) * page_size,
            used_bytes: databases.iter().map(|db| db.bytes).sum(),
            peak_readers: info.number_of_readers,
            max_readers: info.maximum_number_of_readers,
            databases,
        })
    }

    pub fn space(&self) -> Result<Space> {
        let txn = self.env.read_txn()?;
        let page_size = u64::from(self.dbs.events.stat(&txn)?.page_size);
        Ok(Space {
            used_bytes: self.dbs.used_pages(&txn)? * page_size,
            save_limit_bytes: self.limits.save_pages * page_size,
            deletion_request_limit_bytes: self.limits.deletion_request_pages * page_size,
        })
    }

    pub fn sync(&self) -> Result<()> {
        Ok(self.env.force_sync()?)
    }
}

#[allow(unsafe_code)]
pub(crate) fn open_env(
    path: &Path,
    options: &StoreOptions,
    access: Access,
) -> Result<Env<WithoutTls>> {
    let mut flags = EnvFlags::empty();
    match options.durability {
        Durability::Full => {}
        Durability::DeferMeta => flags |= EnvFlags::NO_META_SYNC,
        Durability::None => flags |= EnvFlags::NO_SYNC,
    }
    if !options.read_ahead {
        flags |= EnvFlags::NO_READ_AHEAD;
    }
    let map_size = options
        .map_size
        .max(1)
        .checked_next_multiple_of(MAP_SIZE_UNIT)
        .ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "map size is too large")
        })?;

    let mut builder = EnvOpenOptions::new().read_txn_without_tls();
    builder
        .max_readers(options.max_readers)
        .max_dbs(MAX_DATABASES);
    match access {
        Access::Write => {
            builder.map_size(map_size);
        }
        Access::ReadOnly => flags |= EnvFlags::READ_ONLY,
    }
    unsafe { builder.flags(flags) };
    let env = unsafe { builder.open(path)? };
    Ok(env)
}

fn open_db<'e>(
    opener: &DatabaseOpener<'e, WithoutTls>,
    txn: &mut RwTxn<'e>,
    name: &str,
) -> Result<heed::Database<'e, Bytes, Bytes>> {
    Ok(opener.create_database(txn, Some(name))?)
}

fn check_schema(
    txn: &mut RwTxn<'_>,
    meta: heed::Database<'_, Bytes, Bytes>,
    events: heed::Database<'_, Bytes, Bytes>,
) -> Result<()> {
    match meta.get(txn, META_SCHEMA)? {
        Some(bytes) => check_schema_version(bytes)?,
        None if events.is_empty(txn)? => {
            meta.put(txn, META_SCHEMA, &SCHEMA_VERSION.to_be_bytes())?;
        }
        None => return Err(StoreError::Corrupt("missing schema version")),
    }
    Ok(())
}

pub(crate) fn check_schema_version(bytes: &[u8]) -> Result<()> {
    let found = bytes
        .try_into()
        .map(u32::from_be_bytes)
        .map_err(|_| StoreError::Corrupt("unreadable schema version"))?;
    if found != SCHEMA_VERSION {
        return Err(StoreError::SchemaVersion {
            found,
            expected: SCHEMA_VERSION,
        });
    }
    Ok(())
}

pub(crate) fn parse_slot(bytes: &[u8]) -> Result<Slot> {
    Slot::from_bytes(bytes).ok_or(StoreError::Corrupt("wrong length of an index value"))
}

pub(crate) fn read_next_serial(dbs: &Dbs, txn: &RoTxn<'_>) -> Result<u64> {
    let stored = match dbs.meta.get(txn, META_NEXT_SERIAL)? {
        Some(bytes) => bytes
            .try_into()
            .map(u64::from_be_bytes)
            .map_err(|_| StoreError::Corrupt("unreadable next serial"))?,
        None => FIRST_SERIAL,
    };
    if let Some((last, _)) = dbs.events.last(txn)? {
        let last = last
            .try_into()
            .map(u64::from_be_bytes)
            .map_err(|_| StoreError::Corrupt("wrong length of a record key"))?;
        if last >= stored {
            return Err(StoreError::Corrupt(
                "next serial is not greater than the stored ones",
            ));
        }
    }
    Ok(stored)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 作成するデータベースはすべて名前の一覧にある() {
        let test_binary = std::env::current_exe().unwrap();
        let dir = tempfile::tempdir_in(test_binary.parent().unwrap()).unwrap();
        let store = Store::open(dir.path(), &StoreOptions::new(16 * 1024 * 1024)).unwrap();
        let txn = store.env.read_txn().unwrap();
        let unnamed = store
            .env
            .open_databases_and_commit(store.env.read_txn().unwrap(), |opener, txn| -> Result<_> {
                Ok(match opener.open_database::<Bytes, Bytes>(txn, None)? {
                    Some(db) => CommitOrAbort::Commit(db),
                    None => CommitOrAbort::Abort(()),
                })
            })
            .unwrap()
            .unwrap_commit();
        let existing: Vec<&[u8]> = unnamed
            .iter(&txn)
            .unwrap()
            .map(|entry| entry.unwrap().0)
            .collect();
        let mut named = store.dbs.named().map(|(name, _)| name.as_bytes());
        named.sort_unstable();
        assert_eq!(existing, named);
    }
}
