mod common;

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

use common::*;
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::sample::{Index, select};
use sabotenic_proto::{Event, EventView, Filter, Id, KindClass, Pubkey, TagFilter, classify};
use sabotenic_store::{Count, Progress, Query, WriteOutcome};

#[derive(Default)]
struct Model {
    events: Vec<Event>,
    deleted_ids: HashSet<(String, Pubkey)>,
    deleted_addresses: HashMap<String, u64>,
}

fn address(ev: &Event) -> Option<String> {
    let d = match classify(ev.kind) {
        KindClass::Replaceable => "",
        KindClass::Addressable => ev.d_tag(),
        _ => return None,
    };
    Some(format!("{}:{}:{d}", ev.kind, hex(&ev.pubkey)))
}

fn alive(ev: &Event, now: u64) -> bool {
    ev.expiration().is_none_or(|at| at > now)
}

fn order(ev: &Event) -> (Reverse<u64>, Id) {
    (Reverse(ev.created_at), ev.id)
}

impl Model {
    fn write(&mut self, ev: &Event, now: u64) -> WriteOutcome {
        self.events.retain(|old| alive(old, now));
        if !alive(ev, now) {
            return WriteOutcome::Expired;
        }
        if classify(ev.kind) == KindClass::Ephemeral {
            return WriteOutcome::Ephemeral;
        }
        if self.events.iter().any(|old| old.id == ev.id) {
            return WriteOutcome::Duplicate;
        }
        let addr = address(ev);
        if ev.kind != 5 {
            let until = addr
                .as_ref()
                .and_then(|addr| self.deleted_addresses.get(addr));
            if self.deleted_ids.contains(&(hex(&ev.id), ev.pubkey))
                || until.is_some_and(|until| ev.created_at <= *until)
            {
                return WriteOutcome::Deleted;
            }
        }
        let mut outcome = WriteOutcome::Stored;
        if addr.is_some()
            && let Some(at) = self.events.iter().position(|old| address(old) == addr)
        {
            if order(&self.events[at]) < order(ev) {
                return WriteOutcome::Superseded;
            }
            self.events.remove(at);
            outcome = WriteOutcome::Replaced;
        }
        self.events.push(ev.clone());
        if ev.kind == 5 {
            self.delete(ev);
        }
        outcome
    }

    fn delete(&mut self, request: &Event) {
        for tag in request.tags.iter().filter(|tag| tag.len() >= 2) {
            let value = &tag[1];
            if tag[0] == "e" {
                self.deleted_ids.insert((value.clone(), request.pubkey));
                self.events.retain(|old| {
                    old.kind == 5 || old.pubkey != request.pubkey || hex(&old.id) != *value
                });
            } else if tag[0] == "a" && value.contains(&format!(":{}:", hex(&request.pubkey))) {
                let until = self.deleted_addresses.entry(value.clone()).or_insert(0);
                *until = (*until).max(request.created_at);
                self.events.retain(|old| {
                    address(old).as_ref() != Some(value) || old.created_at > request.created_at
                });
            }
        }
    }

    fn select(&self, filter: &Filter, now: u64) -> Vec<Id> {
        let mut found: Vec<&Event> = self
            .events
            .iter()
            .filter(|ev| alive(ev, now) && filter.matches(*ev))
            .collect();
        found.sort_by_key(|ev| order(ev));
        found.truncate(filter.limit.map_or(usize::MAX, |n| n as usize));
        found.iter().map(|ev| ev.id).collect()
    }

    fn query(&self, filters: &[Filter], now: u64) -> Vec<Id> {
        let mut seen = HashSet::new();
        filters
            .iter()
            .flat_map(|filter| self.select(filter, now))
            .filter(|id| seen.insert(*id))
            .collect()
    }

    fn count(&self, filters: &[Filter], now: u64) -> u64 {
        self.events
            .iter()
            .filter(|ev| alive(ev, now) && filters.iter().any(|f| f.matches(*ev)))
            .count() as u64
    }
}

const KINDS: [u16; 11] = [0, 1, 1, 5, 5, 7, 10002, 20001, 30023, 30023, 30024];
const TIMES: [u64; 8] = [0, 100, 101, 102, 103, 104, 500, u64::MAX];

fn authors() -> impl Strategy<Value = Pubkey> {
    let mut same_first_half = [1; 32];
    same_first_half[15] = 9;
    prop_oneof![
        3 => Just([1; 32]),
        1 => Just([2; 32]),
        1 => Just(same_first_half),
    ]
}

fn values() -> impl Strategy<Value = String> {
    let long = "x".repeat(600);
    prop_oneof![
        3 => select(vec!["", "a", "ab", "abc"]).prop_map(str::to_string),
        1 => select(vec![
            "x".repeat(254),
            "x".repeat(255),
            long.clone(),
            format!("{long}y"),
        ]),
    ]
}

#[derive(Debug, Clone)]
enum RawTag {
    Event(Index),
    AddressOfEvent(Index),
    Address(u16, Pubkey, String),
    Plain(&'static str, String),
    Expiration(u64),
    NoValue(&'static str),
}

fn tags() -> impl Strategy<Value = RawTag> {
    let kinds = select(vec![0u16, 1, 10002, 30023, 30024]);
    let plain = select(vec!["t", "t", "t", "t", "T", "d", "d", "title"]);
    prop_oneof![
        2 => any::<Index>().prop_map(RawTag::Event),
        3 => any::<Index>().prop_map(RawTag::AddressOfEvent),
        2 => (kinds, authors(), values()).prop_map(|(k, p, d)| {
            RawTag::Address(k, p, if k < 30000 { String::new() } else { d })
        }),
        4 => (plain, values()).prop_map(|(name, value)| RawTag::Plain(name, value)),
        1 => (995..1015u64).prop_map(RawTag::Expiration),
        1 => select(vec!["d", "e", "t"]).prop_map(RawTag::NoValue),
    ]
}

fn make_id(n: usize, head: u8, middle: u8) -> Id {
    let mut id = [head; 32];
    id[8] = middle;
    id[9..16].copy_from_slice(&(n as u64).to_be_bytes()[1..]);
    id
}

fn events() -> impl Strategy<Value = Vec<Event>> {
    let raw = (
        (select(vec![0u8, 1, u8::MAX]), any::<u8>()),
        authors(),
        select(TIMES.to_vec()),
        select(KINDS.to_vec()),
        vec(tags(), 0..5),
    );
    vec(raw, 1..40).prop_map(|raws| {
        let mut events: Vec<Event> = raws
            .iter()
            .enumerate()
            .map(
                |(n, ((head, middle), pubkey, created_at, kind, tags))| Event {
                    id: make_id(n, *head, *middle),
                    pubkey: *pubkey,
                    created_at: *created_at,
                    kind: *kind,
                    tags: tags
                        .iter()
                        .filter(|tag| !matches!(tag, RawTag::Event(_) | RawTag::AddressOfEvent(_)))
                        .map(|tag| build_tag(tag, &[], &[]))
                        .collect(),
                    content: String::new(),
                    sig: [0; 64],
                },
            )
            .collect();
        let ids: Vec<Id> = events.iter().map(|ev| ev.id).collect();
        let addresses: Vec<Option<String>> = events.iter().map(address).collect();
        for (ev, (.., tags)) in events.iter_mut().zip(&raws) {
            ev.tags = tags
                .iter()
                .map(|tag| build_tag(tag, &ids, &addresses))
                .collect();
        }
        events
    })
}

fn build_tag(tag: &RawTag, ids: &[Id], addresses: &[Option<String>]) -> Vec<String> {
    match tag {
        RawTag::Event(target) => vec!["e".into(), hex(target.get(ids))],
        RawTag::AddressOfEvent(target) => {
            let address = target.get(addresses).clone();
            vec!["a".into(), address.unwrap_or_default()]
        }
        RawTag::Address(kind, pubkey, d) => {
            vec!["a".into(), format!("{kind}:{}:{d}", hex(pubkey))]
        }
        RawTag::Plain(name, value) => vec![name.to_string(), value.clone()],
        RawTag::Expiration(at) => vec!["expiration".into(), at.to_string()],
        RawTag::NoValue(name) => vec![name.to_string()],
    }
}

#[derive(Debug, Clone)]
enum Op {
    Write(Vec<Index>),
    Sweep(usize),
    Tick,
}

fn ops() -> impl Strategy<Value = Vec<Op>> {
    vec(
        prop_oneof![
            6 => vec(any::<Index>(), 1..12).prop_map(Op::Write),
            1 => (0..4usize).prop_map(Op::Sweep),
            1 => Just(Op::Tick),
        ],
        1..12,
    )
}

type RawFilter = (
    Option<Vec<Index>>,
    Option<Vec<Pubkey>>,
    Option<Vec<u16>>,
    Vec<(u8, Vec<Result<String, Index>>)>,
    (Option<u64>, Option<u64>, Option<u64>),
);

fn raw_filters() -> impl Strategy<Value = Vec<RawFilter>> {
    let times = || prop::option::weighted(0.25, select(TIMES.to_vec()));
    let tag_value = prop_oneof![
        3 => values().prop_map(Ok),
        1 => any::<Index>().prop_map(Err),
    ];
    let filter = (
        prop::option::weighted(0.15, vec(any::<Index>(), 0..6)),
        prop::option::weighted(0.4, vec(authors(), 0..5)),
        prop::option::weighted(0.4, vec(select(KINDS.to_vec()), 0..5)),
        prop_oneof![
            2 => Just(vec![]),
            1 => vec((select(b"tttTdea".to_vec()), vec(tag_value, 0..5)), 1..3),
        ],
        (times(), times(), prop::option::weighted(0.5, 0..12u64)),
    );
    vec(filter, 0..4)
}

fn build_filter(raw: RawFilter, events: &[Event]) -> Filter {
    let (ids, authors, kinds, tags, (since, until, limit)) = raw;
    Filter {
        ids: ids.map(|ids| ids.iter().map(|n| n.get(events).id).collect()),
        authors,
        kinds,
        tags: tags
            .into_iter()
            .map(|(name, values)| TagFilter {
                name,
                values: values
                    .into_iter()
                    .map(|value| match value {
                        Ok(text) => text.into_bytes(),
                        Err(n) => hex(&n.get(events).id).into_bytes(),
                    })
                    .collect(),
            })
            .collect(),
        since,
        until,
        limit,
    }
}

fn config(cases: u32) -> ProptestConfig {
    ProptestConfig {
        cases,
        failure_persistence: Some(Box::new(
            proptest::test_runner::FileFailurePersistence::Direct("tests/model.regressions"),
        )),
        ..ProptestConfig::default()
    }
}

proptest! {
    #![proptest_config(config(512))]

    #[test]
    fn 総当たりの実装と一致する(
        events in events(),
        ops in ops(),
        filters in vec(raw_filters(), 1..6),
        budget in 2..20usize,
    ) {
        let t = TestStore::new();
        let mut model = Model::default();
        let mut now = NOW;
        for op in ops {
            match op {
                Op::Write(batch) => {
                    let batch: Vec<Event> =
                        batch.iter().map(|n| n.get(&events).clone()).collect();
                    let expected: Vec<_> = batch.iter().map(|ev| model.write(ev, now)).collect();
                    prop_assert_eq!(write_all(&t.store, &batch, now), expected);
                }
                Op::Sweep(max) => {
                    let swept = t.store.sweep_expired(now, max).unwrap();
                    prop_assert!(swept <= max);
                }
                Op::Tick => now += 5,
            }
        }
        t.verify();

        for raw in filters {
            let filters: Vec<Filter> =
                raw.into_iter().map(|raw| build_filter(raw, &events)).collect();
            for filter in &filters {
                let got = query_ids(&t.store, vec![filter.clone()], now, usize::MAX);
                prop_assert_eq!(got, model.select(filter, now), "{:?}", filter);
            }
            let expected = model.query(&filters, now);
            for budget in [1, budget, usize::MAX] {
                let got = query_ids(&t.store, filters.clone(), now, budget);
                prop_assert_eq!(&got, &expected, "区切り {}、{:?}", budget, &filters);

                let mut count = Count::new(filters.clone(), now);
                while t.store.count_step(&mut count, budget).unwrap() == Progress::More {}
                prop_assert_eq!(count.total(), model.count(&filters, now));
            }
        }

        while t.store.sweep_expired(2_000, 3).unwrap() > 0 {}
        t.verify();
        prop_assert_eq!(t.store.stats().unwrap().events, model.count(&[Filter::default()], 2_000));
    }
}

proptest! {
    #![proptest_config(config(256))]

    #[test]
    fn 途中で書き換えても壊れない(
        events in events(),
        initial in vec(any::<Index>(), 1..40),
        between in vec(vec(any::<Index>(), 0..4), 1..30),
        raw in raw_filters(),
        budget in 1..6usize,
    ) {
        let t = TestStore::new();
        let mut model = Model::default();
        let mut always: Option<HashSet<Id>> = None;
        let mut write = |batch: &[Index], always: &mut Option<HashSet<Id>>| {
            let batch: Vec<Event> = batch.iter().map(|n| n.get(&events).clone()).collect();
            for ev in &batch {
                model.write(ev, NOW);
                if let Some(always) = always {
                    always.retain(|id| model.events.iter().any(|ev| ev.id == *id));
                }
            }
            write_all(&t.store, &batch, NOW);
            always.get_or_insert_with(|| model.events.iter().map(|ev| ev.id).collect());
        };
        write(&initial, &mut always);
        let filters: Vec<Filter> = raw
            .into_iter()
            .map(|raw| Filter { limit: None, ..build_filter(raw, &events) })
            .collect();

        let mut query = Query::new(filters.clone(), NOW);
        let mut got: Vec<Event> = Vec::new();
        let mut between = between.iter();
        while !query.is_done() {
            t.store
                .query_step(&mut query, budget, |rec| {
                    let ev = events.iter().find(|ev| ev.id == *rec.id()).unwrap();
                    assert_eq!(rec.json(), json(ev));
                    got.push(ev.clone());
                    ControlFlow::Continue(())
                })
                .unwrap();
            if let Some(batch) = between.next() {
                write(batch, &mut always);
            }
        }

        let always = always.unwrap_or_default();
        let ids: HashSet<Id> = got.iter().map(|ev| ev.id).collect();
        prop_assert_eq!(ids.len(), got.len(), "同じイベントを 2 回返した");
        for ev in &got {
            prop_assert!(filters.iter().any(|f| f.matches(ev)));
        }
        if let [filter] = filters.as_slice() {
            prop_assert!(got.is_sorted_by_key(order), "{:?}", filter);
        }
        for ev in events.iter().filter(|ev| always.contains(&ev.id)) {
            prop_assert_eq!(ids.contains(&ev.id), filters.iter().any(|f| f.matches(ev)));
        }
        t.verify();
    }
}
