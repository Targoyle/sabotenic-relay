#![allow(dead_code)]

use std::ops::ControlFlow;
use std::path::Path;

use heed::types::Bytes;
use heed::{CommitOrAbort, Database, Env, EnvOpenOptions};
use sabotenic_proto::{Event, EventView, Filter, Id, Pubkey, TagFilter};
use sabotenic_store::{
    Cleaned, Durability, Progress, Query, Store, StoreError, StoreOptions, WriteItem, WriteOutcome,
};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

pub const NOW: u64 = 1_000;
pub const BUDGET: usize = 4_096;
pub const MAP_SIZE: usize = 16 * 1024 * 1024;

const OLD_DATABASES: [&str; 12] = [
    "meta",
    "events",
    "deleted",
    "removing",
    "by_id",
    "by_time",
    "by_author",
    "by_author_kind",
    "by_kind",
    "by_tag",
    "by_replaceable",
    "by_expiration",
];

pub struct TestStore {
    pub store: Store,
    pub dir: TempDir,
}

pub fn options() -> StoreOptions {
    StoreOptions {
        durability: Durability::None,
        ..StoreOptions::new(MAP_SIZE)
    }
}

pub fn temp_dir() -> TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

pub fn open(path: &Path) -> Store {
    Store::open(path, &options()).unwrap()
}

impl TestStore {
    pub fn new() -> Self {
        Self::with(&options())
    }

    pub fn with(options: &StoreOptions) -> Self {
        let dir = temp_dir();
        Self {
            store: Store::open(dir.path(), options).unwrap(),
            dir,
        }
    }

    pub fn reopen(self) -> Self {
        self.reopen_with(&options())
    }

    pub fn reopen_with(self, options: &StoreOptions) -> Self {
        let Self { store, dir } = self;
        drop(store);
        Self {
            store: Store::open(dir.path(), options).unwrap(),
            dir,
        }
    }

    pub fn edit(self, edit: impl FnOnce(&Path)) -> Self {
        let Self { store, dir } = self;
        drop(store);
        edit(dir.path());
        Self {
            store: open(dir.path()),
            dir,
        }
    }

    pub fn clean_all(&self, now: u64) -> Cleaned {
        clean_all(&self.store, now, BUDGET)
    }

    pub fn entries(&self, database: &str) -> u64 {
        let stats = self.store.stats().unwrap();
        let found = stats.databases.iter().find(|db| db.name == database);
        found.unwrap().entries
    }

    pub fn write(&self, ev: &Event) -> WriteOutcome {
        self.write_at(ev, NOW)
    }

    pub fn write_at(&self, ev: &Event, now: u64) -> WriteOutcome {
        write_all(&self.store, std::slice::from_ref(ev), now)[0]
    }

    pub fn vanish(&self, request: &Event, budget: usize) -> (WriteOutcome, Cleaned) {
        request_vanish(&self.store, request, &json(request), NOW, budget).unwrap()
    }

    pub fn write_many(&self, events: &[Event]) -> Vec<WriteOutcome> {
        write_all(&self.store, events, NOW)
    }

    pub fn query(&self, filter: Filter) -> Vec<Id> {
        query_ids(&self.store, vec![filter], NOW, usize::MAX)
    }

    pub fn all(&self) -> Vec<Id> {
        self.query(Filter::default())
    }

    pub fn verify(&self) {
        self.store.verify().unwrap();
    }
}

pub fn json(ev: &Event) -> Vec<u8> {
    format!("json:{:?}", ev.id).into_bytes()
}

pub fn write_all(store: &Store, events: &[Event], now: u64) -> Vec<WriteOutcome> {
    write_in_steps(store, events, now, BUDGET)
}

pub fn write_in_steps(
    store: &Store,
    events: &[Event],
    now: u64,
    budget: usize,
) -> Vec<WriteOutcome> {
    let jsons: Vec<Vec<u8>> = events.iter().map(json).collect();
    let mut outcomes = Vec::new();
    while outcomes.len() < events.len() {
        let items = events.iter().zip(jsons.iter().map(Vec::as_slice));
        let written = store
            .write_batch(items.skip(outcomes.len()), now, budget)
            .unwrap();
        assert!(!written.outcomes.is_empty(), "1 件も進まない");
        outcomes.extend(written.outcomes);
    }
    assert_eq!(outcomes.len(), events.len());
    outcomes
}

pub fn write_one(store: &Store, ev: &Event, json: &[u8]) -> Result<WriteOutcome, StoreError> {
    let written = store.write_batch([(ev, json)], NOW, BUDGET)?;
    assert_eq!(written.outcomes.len(), 1);
    Ok(written.outcomes[0])
}

pub fn request_vanish(
    store: &Store,
    request: &Event,
    json: &[u8],
    now: u64,
    budget: usize,
) -> Result<(WriteOutcome, Cleaned), StoreError> {
    let written = store.write_batch([WriteItem::vanish_request(request, json)], now, budget)?;
    assert_eq!(written.outcomes.len(), 1);
    Ok((written.outcomes[0], written.cleaned))
}

pub fn clean_all(store: &Store, now: u64, budget: usize) -> Cleaned {
    let mut total = Cleaned::default();
    loop {
        let cleaned = store.clean_up(now, budget).unwrap();
        total.removed += cleaned.removed;
        total.damaged += cleaned.damaged;
        if !cleaned.has_backlog {
            return total;
        }
    }
}

pub fn query_ids(store: &Store, filters: Vec<Filter>, now: u64, budget: usize) -> Vec<Id> {
    finished_query(store, filters, now, budget).0
}

pub fn finished_query(
    store: &Store,
    filters: Vec<Filter>,
    now: u64,
    budget: usize,
) -> (Vec<Id>, Query) {
    let mut query = Query::new(filters, now);
    let mut ids = Vec::new();
    loop {
        let progress = store
            .query_step(&mut query, budget, |rec| {
                ids.push(*rec.id());
                ControlFlow::Continue(())
            })
            .unwrap();
        assert_eq!(progress == Progress::Done, query.is_done());
        if progress == Progress::Done {
            return (ids, query);
        }
    }
}

pub fn id(n: u8) -> Id {
    [n; 32]
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn event(n: u8, author: u8, kind: u16, created_at: u64, tags: &[&[&str]]) -> Event {
    Event {
        id: id(n),
        pubkey: [author; 32],
        created_at,
        kind,
        tags: tags
            .iter()
            .map(|tag| tag.iter().map(|s| s.to_string()).collect())
            .collect(),
        content: String::new(),
        sig: [0; 64],
    }
}

pub fn tag_condition(name: u8, values: impl IntoIterator<Item = Vec<u8>>) -> TagFilter {
    TagFilter {
        name,
        values: values.into_iter().collect(),
    }
}

pub fn tag_filter(name: u8, values: &[&str]) -> Filter {
    let values = values.iter().map(|v| v.as_bytes().to_vec());
    Filter {
        tags: vec![tag_condition(name, values)],
        ..Default::default()
    }
}

pub fn with_many_tags(mut ev: Event, count: usize) -> Event {
    let salt = ev.id[0];
    ev.tags
        .extend((0..count).map(|n| vec!["t".to_string(), format!("{salt}-{n}")]));
    ev
}

pub fn request_for(n: u8, author: u8, targets: &[Event]) -> Event {
    let mut request = event(n, author, 5, 900, &[]);
    request.tags = targets
        .iter()
        .map(|ev| vec!["e".to_string(), hex(&ev.id)])
        .collect();
    request
}

fn open_raw(dir: &Path, name: &str) -> (Env, Database<'static, Bytes, Bytes>) {
    let mut builder = EnvOpenOptions::new();
    builder.map_size(MAP_SIZE).max_dbs(16);
    let env = unsafe { builder.open(dir) }.unwrap();
    let db = env
        .create_databases_and_commit(env.write_txn().unwrap(), |opener, txn| {
            opener
                .create_database::<Bytes, Bytes>(txn, Some(name))
                .map(CommitOrAbort::<_, ()>::Commit)
        })
        .unwrap()
        .unwrap_commit();
    (env, db)
}

pub fn put_raw(dir: &Path, name: &str, key: &[u8], value: &[u8]) {
    let (env, db) = open_raw(dir, name);
    let mut txn = env.write_txn().unwrap();
    db.put(&mut txn, key, value).unwrap();
    txn.commit().unwrap();
}

pub fn read_raw(dir: &Path, name: &str) -> Vec<(Vec<u8>, Vec<u8>)> {
    let (env, db) = open_raw(dir, name);
    let txn = env.read_txn().unwrap();
    db.iter(&txn)
        .unwrap()
        .map(|entry| entry.unwrap())
        .map(|(key, value)| (key.to_vec(), value.to_vec()))
        .collect()
}

pub fn hash_key(parts: &[&[u8]]) -> Vec<u8> {
    Sha256::digest(parts.concat())[..16].to_vec()
}

pub fn put_all_raw(dir: &Path, name: &str, entries: &[(Vec<u8>, Vec<u8>)]) {
    let (env, db) = open_raw(dir, name);
    let mut txn = env.write_txn().unwrap();
    for (key, value) in entries {
        db.put(&mut txn, key, value).unwrap();
    }
    txn.commit().unwrap();
}

pub fn gift_wrap(n: u8, recipient: &Pubkey, created_at: u64) -> Event {
    event(n, 200, 1059, created_at, &[&["p", &hex(recipient)]])
}

pub fn by_author(author: u8) -> Filter {
    Filter {
        authors: Some(vec![[author; 32]]),
        ..Filter::default()
    }
}

pub fn numbered(n: u32, author: u8, kind: u16, created_at: u64, tags: &[&[&str]]) -> Event {
    let mut ev = event(0, author, kind, created_at, tags);
    ev.id[..4].copy_from_slice(&n.wrapping_mul(0x9e37_79b1).to_be_bytes());
    ev.id[4..8].copy_from_slice(&n.to_be_bytes());
    ev
}

pub fn assert_only_visible(t: &TestStore, hidden: &[Event], visible: &[Id]) {
    assert_eq!(t.all(), visible);
    for filter in [
        Filter::default(),
        by_author(1),
        Filter {
            kinds: Some(vec![1, 1059]),
            ..by_author(1)
        },
        Filter {
            kinds: Some(vec![1, 1059]),
            ..Filter::default()
        },
        tag_filter(b'p', &[&hex(&[1; 32])]),
        Filter {
            ids: Some(hidden.iter().map(|ev| ev.id).collect()),
            ..Filter::default()
        },
        Filter {
            authors: Some((0..20).map(|author| [author; 32]).collect()),
            since: Some(0),
            ..Filter::default()
        },
    ] {
        let found = t.query(filter.clone());
        assert!(found.iter().all(|id| visible.contains(id)), "{filter:?}");
        let counted = t.store.count_all(vec![filter.clone()], NOW).unwrap();
        assert_eq!(counted, found.len() as u64, "{filter:?}");
    }
    for ev in hidden {
        assert!(!t.store.contains(&ev.id).unwrap());
    }
    let snapshot = t.store.snapshot().unwrap();
    let mut readable = Vec::new();
    for serial in 1..snapshot.next_serial().unwrap() {
        let record = snapshot.record(serial).unwrap();
        assert_eq!(snapshot.contains(serial).unwrap(), record.is_some());
        readable.extend(record.map(|record| *record.id()));
    }
    readable.sort_unstable();
    let mut expected = visible.to_vec();
    expected.sort_unstable();
    assert_eq!(readable, expected);
}

pub fn copy_without_vanish_databases(from: &Path, to: &Path) {
    for name in OLD_DATABASES {
        put_all_raw(to, name, &read_raw(from, name));
    }
}
