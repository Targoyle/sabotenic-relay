mod common;

use std::collections::{HashMap, HashSet};

use common::*;
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::sample::{Index, select};
use sabotenic_proto::{Event, EventView, Filter, Id, KindClass, classify};
use sabotenic_store::{Export, Progress, Store, WriteOutcome};

fn step(store: &Store, export: &mut Export, budget: usize, ids: &mut Vec<Id>) -> Progress {
    store
        .export_step(export, NOW, budget, |record| ids.push(*record.id()))
        .unwrap()
}

fn export_with(store: &Store, filter: Filter, budget: usize) -> (Vec<Id>, Export) {
    let mut export = Export::new(filter);
    let mut ids = Vec::new();
    while step(store, &mut export, budget, &mut ids) == Progress::More {}
    assert!(export.is_done());
    (ids, export)
}

fn exported(store: &Store, filter: Filter) -> Vec<Id> {
    let (ids, export) = export_with(store, filter, usize::MAX);
    assert_eq!(export.damaged(), 0);
    ids
}

#[test]
fn 現存するイベントを保存した順に_削除依頼も含めて読む() {
    let t = TestStore::new();
    let events = [
        event(1, 1, 1, 300, &[]),
        event(2, 1, 10002, 100, &[]),
        event(3, 1, 1, 200, &[&["expiration", "1001"]]),
        event(4, 1, 10002, 101, &[]),
        event(5, 1, 1, 50, &[&["expiration", "2000"]]),
        event(6, 1, 5, 400, &[&["e", &hex(&id(1))]]),
        event(7, 2, 62, 401, &[&["relay", "ALL_RELAYS"]]),
        event(8, 2, 1, 402, &[]),
    ];
    t.write_many(&events);
    let read_at = |now| {
        let mut export = Export::new(Filter::default());
        let mut ids = Vec::new();
        let sink = |record: &sabotenic_store::Record<'_>| {
            assert_eq!(record.json(), json(&events[record.id()[0] as usize - 1]));
            ids.push(record.id()[0]);
        };
        let progress = t.store.export_step(&mut export, now, usize::MAX, sink);
        assert_eq!(progress.unwrap(), Progress::Done);
        ids
    };
    assert_eq!(read_at(1000), [3, 4, 5, 6, 7, 8]);
    assert_eq!(read_at(1001), [4, 5, 6, 7, 8]);
    t.clean_all(NOW);
    assert_eq!(read_at(1001), [4, 5, 6, 7, 8]);
}

#[test]
fn コストの上限ごとに区切っても_同じ結果になる() {
    let t = TestStore::new();
    let events: Vec<Event> = (1..=40).map(|n| event(n, 1, 1, 1, &[])).collect();
    t.write_many(&events);
    let all: Vec<Id> = events.iter().map(|ev| ev.id).collect();
    for budget in [0, 1, 3, 40, 41, usize::MAX] {
        let (ids, _) = export_with(&t.store, Filter::default(), budget);
        assert_eq!(ids, all, "{budget}");
    }

    let mut export = Export::new(Filter::default());
    let mut ids = Vec::new();
    assert_eq!(step(&t.store, &mut export, 7, &mut ids), Progress::More);
    assert_eq!(ids, all[..7]);
}

#[test]
fn 大きなイベントは_サイズに応じてコストを数える() {
    let t = TestStore::new();
    let events: Vec<Event> = (1..=6).map(|n| event(n, 1, 1, 1, &[])).collect();
    for ev in &events {
        write_one(&t.store, ev, &vec![b'x'; 40 * 1024]).unwrap();
    }
    let mut export = Export::new(Filter::default());
    let mut ids = Vec::new();
    assert_eq!(step(&t.store, &mut export, 22, &mut ids), Progress::More);
    assert_eq!(ids.len(), 2);
}

#[test]
fn 時刻_kind_著者で絞り込める() {
    let t = TestStore::new();
    t.write_many(&[
        event(1, 1, 1, 100, &[]),
        event(2, 2, 1, 200, &[]),
        event(3, 1, 7, 300, &[]),
        event(4, 2, 7, 400, &[]),
    ]);
    let ids = |filter| -> Vec<u8> {
        let ids = exported(&t.store, filter);
        ids.iter().map(|id| id[0]).collect()
    };
    let between = Filter {
        since: Some(200),
        until: Some(300),
        ..Filter::default()
    };
    assert_eq!(ids(between.clone()), [2, 3]);
    let by_kind = Filter {
        kinds: Some(vec![7]),
        ..Filter::default()
    };
    assert_eq!(ids(by_kind), [3, 4]);
    let by_author = Filter {
        authors: Some(vec![[1; 32]]),
        ..between
    };
    assert_eq!(ids(by_author), [3]);
}

#[test]
fn 破損したレコードとキーを飛ばして_件数を数える() {
    let t = TestStore::new();
    let events: Vec<Event> = (1..=6).map(|n| event(n, 1, 1, 1, &[])).collect();
    t.write_many(&events);
    let t = t.edit(|dir| {
        put_raw(dir, "events", &2u64.to_be_bytes(), b"broken");
        put_raw(dir, "events", &[0, 0, 0, 0, 0, 0, 0, 4, 9], b"?");
        put_raw(dir, "events", &[0, 0, 0, 0, 0, 0, 0, 4, 9, 9], b"?");
        put_raw(dir, "events", &[0, 0, 0, 0, 0, 0, 0, 8, 9], b"?");
        put_raw(dir, "events", &10u64.to_be_bytes(), b"broken");
    });
    for budget in [1, 2, 3, usize::MAX] {
        let (ids, export) = export_with(&t.store, Filter::default(), budget);
        assert_eq!(ids, [id(1), id(3), id(4), id(5), id(6)], "{budget}");
        assert_eq!(export.damaged(), 5, "{budget}");
    }
}

#[test]
fn 途中で置き換えられたイベントは_新しいほうを必ず読む() {
    let t = TestStore::new();
    t.write_many(&[event(1, 1, 1, 1, &[]), event(2, 1, 10002, 100, &[])]);
    let mut export = Export::new(Filter::default());
    let mut ids = Vec::new();
    assert_eq!(step(&t.store, &mut export, 1, &mut ids), Progress::More);
    t.write(&event(3, 1, 10002, 101, &[]));
    t.clean_all(NOW);
    while step(&t.store, &mut export, 1, &mut ids) == Progress::More {}
    assert_eq!(ids, [id(1), id(3)]);
}

const KINDS: [u16; 9] = [0, 1, 1, 5, 5, 7, 10002, 30023, 30023];

#[derive(Debug, Clone)]
enum RawTag {
    EventId(Index),
    Address(u8, u16, &'static str),
    Plain(&'static str, &'static str),
    Expiration(u64),
}

fn raw_tag() -> impl Strategy<Value = RawTag> {
    let value = || select(vec!["", "a", "b"]);
    let kind = select(vec![0u16, 10002, 30023]);
    prop_oneof![
        3 => any::<Index>().prop_map(RawTag::EventId),
        2 => (1..4u8, kind, value()).prop_map(|(author, kind, d)| {
            RawTag::Address(author, kind, if kind < 30000 { "" } else { d })
        }),
        4 => (select(vec!["t", "d", "d"]), value()).prop_map(|(name, value)| RawTag::Plain(name, value)),
        1 => (995..1005u64).prop_map(RawTag::Expiration),
    ]
}

fn numbered_id(n: usize) -> Id {
    let mut id = [(n % 3) as u8; 32];
    id[8..16].copy_from_slice(&(n as u64).to_be_bytes());
    id
}

fn events() -> impl Strategy<Value = Vec<Event>> {
    let raw = (
        1..4u8,
        select(KINDS.to_vec()),
        90..110u64,
        vec(raw_tag(), 0..4),
    );
    vec(raw, 1..60).prop_map(|raws| {
        let ids: Vec<Id> = (0..raws.len()).map(numbered_id).collect();
        let tag = |tag: &RawTag| match tag {
            RawTag::EventId(target) => vec!["e".to_owned(), hex(target.get(&ids))],
            RawTag::Address(author, kind, d) => {
                vec![
                    "a".to_owned(),
                    format!("{kind}:{}:{d}", hex(&[*author; 32])),
                ]
            }
            RawTag::Plain(name, value) => vec![(*name).to_owned(), (*value).to_owned()],
            RawTag::Expiration(at) => vec!["expiration".to_owned(), at.to_string()],
        };
        let is_kept_on_request =
            |kind: u16, tag: &&RawTag| kind != 5 || !matches!(tag, RawTag::Expiration(_));
        let build =
            |(n, (author, kind, created_at, tags)): (usize, &(u8, u16, u64, Vec<RawTag>))| Event {
                id: ids[n],
                pubkey: [*author; 32],
                created_at: *created_at,
                kind: *kind,
                tags: tags
                    .iter()
                    .filter(|tag| is_kept_on_request(*kind, tag))
                    .map(tag)
                    .collect(),
                content: String::new(),
                sig: [0; 64],
            };
        raws.iter().enumerate().map(build).collect()
    })
}

fn filters() -> Vec<Filter> {
    let mut filters = vec![Filter::default()];
    filters.extend(KINDS.map(|kind| Filter {
        kinds: Some(vec![kind]),
        ..Filter::default()
    }));
    filters.extend((1..4).map(|author| Filter {
        authors: Some(vec![[author; 32]]),
        ..Filter::default()
    }));
    for name in *b"tdea" {
        filters.push(tag_filter(name, &["", "a", "b"]));
    }
    filters.push(Filter {
        since: Some(95),
        until: Some(103),
        limit: Some(7),
        ..Filter::default()
    });
    filters
}

fn assert_same_answers(a: &Store, b: &Store) {
    for filter in filters() {
        let answer = |store| query_ids(store, vec![filter.clone()], NOW, usize::MAX);
        assert_eq!(answer(a), answer(b), "{filter:?}");
    }
}

#[derive(Debug, Clone)]
enum Op {
    Write(usize),
    CleanUp(usize),
    Export(usize),
}

fn ops() -> impl Strategy<Value = Vec<Op>> {
    let op = prop_oneof![
        3 => (1..12usize).prop_map(Op::Write),
        1 => (1..30usize).prop_map(Op::CleanUp),
        3 => (1..12usize).prop_map(Op::Export),
    ];
    vec(op, 0..30)
}

fn restore(events: &[Event], ids: &[Id]) -> TestStore {
    let by_id: HashMap<Id, &Event> = events.iter().map(|ev| (ev.id, ev)).collect();
    let lines: Vec<Event> = ids.iter().map(|id| by_id[id].clone()).collect();
    let restored = TestStore::new();
    restored.write_many(&lines);
    restored
}

fn accepted(outcomes: &[WriteOutcome]) -> Vec<bool> {
    outcomes.iter().map(|outcome| outcome.is_stored()).collect()
}

fn is_requested_to_delete(events: &[Event], target: &Event) -> bool {
    let tag = vec!["e".to_owned(), hex(&target.id)];
    let mut requests = events.iter().filter(|ev| ev.kind == 5);
    requests.any(|request| request.pubkey == target.pubkey && request.tags.contains(&tag))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(400))]

    #[test]
    fn 書き出したイベントを新しいデータベースに保存すると_元のデータベースと同じ状態になる(
        events in events(),
        clean_up_budget in 0..60usize,
        export_budget in 1..20usize,
    ) {
        let source = TestStore::new();
        source.write_many(&events);
        source.store.clean_up(NOW, clean_up_budget).unwrap();
        let (ids, _) = export_with(&source.store, Filter::default(), export_budget);
        let restored = restore(&events, &ids);
        assert_same_answers(&source.store, &restored.store);

        let [again, in_restored] = [&source, &restored].map(|t| accepted(&t.write_many(&events)));
        prop_assert_eq!(again, in_restored);
        assert_same_answers(&source.store, &restored.store);
        restored.clean_all(NOW);
        restored.verify();
    }

    #[test]
    fn 書き出しの途中で更新があっても_書き出しを終えた時点のイベントをすべて含み_削除済みのイベントは戻らない(
        events in events(),
        written_first in any::<Index>(),
        ops in ops(),
    ) {
        let source = TestStore::new();
        let (first, mut rest) = events.split_at(written_first.index(events.len()));
        source.write_many(first);

        let mut export = Export::new(Filter::default());
        let mut ids = Vec::new();
        for op in ops {
            match op {
                Op::Write(count) => {
                    let (now, later) = rest.split_at(count.min(rest.len()));
                    source.write_many(now);
                    rest = later;
                }
                Op::CleanUp(budget) => {
                    source.store.clean_up(NOW, budget).unwrap();
                }
                Op::Export(budget) => {
                    if step(&source.store, &mut export, budget, &mut ids) == Progress::Done {
                        break;
                    }
                }
            }
        }
        while step(&source.store, &mut export, 5, &mut ids) == Progress::More {}
        let written = &events[..events.len() - rest.len()];

        let restored = restore(&events, &ids);
        let expected: HashSet<Id> = source.all().into_iter().collect();
        let found: HashSet<Id> = restored.all().into_iter().collect();
        prop_assert!(found.is_superset(&expected));
        for ev in events.iter().filter(|ev| found.contains(&ev.id) && !expected.contains(&ev.id)) {
            prop_assert!(classify(ev.kind) != KindClass::Regular, "{ev:?}");
            prop_assert!(!is_requested_to_delete(written, ev), "{ev:?}");
        }
        if found == expected {
            assert_same_answers(&source.store, &restored.store);
        }
    }
}
