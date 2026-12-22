#![allow(dead_code)]

use std::ops::ControlFlow;
use std::path::Path;

use sabotenic_proto::{Event, EventView, Filter, Id, TagFilter};
use sabotenic_store::{Durability, Progress, Query, Store, StoreOptions, WriteOutcome};
use tempfile::TempDir;

pub const NOW: u64 = 1_000;

pub struct TestStore {
    pub store: Store,
    pub dir: TempDir,
}

pub fn options() -> StoreOptions {
    StoreOptions {
        durability: Durability::None,
        ..StoreOptions::new(16 * 1024 * 1024)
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
        let dir = temp_dir();
        Self {
            store: open(dir.path()),
            dir,
        }
    }

    pub fn write(&self, ev: &Event) -> WriteOutcome {
        self.write_at(ev, NOW)
    }

    pub fn write_at(&self, ev: &Event, now: u64) -> WriteOutcome {
        write_all(&self.store, std::slice::from_ref(ev), now)[0]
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
    let jsons: Vec<Vec<u8>> = events.iter().map(json).collect();
    let items = events.iter().zip(jsons.iter().map(Vec::as_slice));
    store.write_batch(items, now).unwrap()
}

pub fn query_ids(store: &Store, filters: Vec<Filter>, now: u64, budget: usize) -> Vec<Id> {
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
            return ids;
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

pub fn tag_filter(name: u8, values: &[&str]) -> Filter {
    Filter {
        tags: vec![TagFilter {
            name,
            values: values.iter().map(|v| v.as_bytes().to_vec()).collect(),
        }],
        ..Default::default()
    }
}
