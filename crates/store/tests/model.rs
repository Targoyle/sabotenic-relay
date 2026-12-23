mod common;

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

use common::*;
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::sample::{Index, select};
use sabotenic_proto::{Event, EventView, Filter, HyperLogLog, Id, KindClass, Pubkey, classify};
use sabotenic_store::{Completeness, Count, Progress, Query, WriteOutcome};

#[derive(Default)]
struct Model {
    events: Vec<Event>,
    deleted_ids: HashSet<(String, Pubkey)>,
    deleted_addresses: HashMap<String, u64>,
    vanished_until: HashMap<Pubkey, u64>,
    vanished_wraps: HashSet<Id>,
    refuses_wraps_by_time: bool,
}

fn address(ev: &Event) -> Option<String> {
    let d = match classify(ev.kind) {
        KindClass::Replaceable => "",
        KindClass::Addressable => ev.d_tag(),
        _ => return None,
    };
    Some(format!("{}:{}:{d}", ev.kind, hex(&ev.pubkey)))
}

fn is_deletable(ev: &Event) -> bool {
    ev.kind != 5 && ev.kind != 62
}

fn is_gift_wrap_for(ev: &Event, pubkey: &Pubkey) -> bool {
    let recipient = hex(pubkey);
    let has_recipient = |tag: &Vec<String>| tag.len() >= 2 && tag[0] == "p" && tag[1] == recipient;
    ev.kind == 1059 && ev.tags.iter().any(has_recipient)
}

fn belongs_to(ev: &Event, pubkey: &Pubkey) -> bool {
    ev.pubkey == *pubkey || is_gift_wrap_for(ev, pubkey)
}

fn comparable(batch: &[Event], outcomes: Vec<WriteOutcome>) -> Vec<WriteOutcome> {
    let is_wrap = batch.iter().map(|ev| ev.kind == 1059);
    outcomes
        .into_iter()
        .zip(is_wrap)
        .map(|(outcome, is_wrap)| match outcome {
            WriteOutcome::Vanished if is_wrap => WriteOutcome::Deleted,
            outcome => outcome,
        })
        .collect()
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
        if self.has_vanished(ev) {
            return WriteOutcome::Vanished;
        }
        if self.events.iter().any(|old| old.id == ev.id) {
            return WriteOutcome::Duplicate;
        }
        let addr = address(ev);
        if is_deletable(ev) {
            let until = addr
                .as_ref()
                .and_then(|addr| self.deleted_addresses.get(addr));
            let is_requested = |(id, requester): &(String, Pubkey)| {
                *id == hex(&ev.id) && belongs_to(ev, requester)
            };
            if self.deleted_ids.iter().any(is_requested)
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
                    !is_deletable(old)
                        || !belongs_to(old, &request.pubkey)
                        || hex(&old.id) != *value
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

    fn has_vanished(&self, ev: &Event) -> bool {
        let until = self.vanished_until.get(&ev.pubkey);
        let covers_wrap = |(recipient, until): (&Pubkey, &u64)| {
            ev.created_at <= *until && is_gift_wrap_for(ev, recipient)
        };
        ev.kind != 62 && until.is_some_and(|until| ev.created_at <= *until)
            || self.vanished_wraps.contains(&ev.id)
            || self.refuses_wraps_by_time && self.vanished_until.iter().any(covers_wrap)
    }

    fn vanish(&mut self, request: &Event, now: u64) -> WriteOutcome {
        self.events.retain(|old| alive(old, now));
        if !alive(request, now) {
            return WriteOutcome::Expired;
        }
        let is_stored = self.events.iter().any(|old| old.id == request.id);
        let known_until = self.vanished_until.get(&request.pubkey);
        let covers_more = known_until.is_none_or(|until| *until < request.created_at);
        if is_stored && !covers_more {
            return WriteOutcome::Duplicate;
        }
        if !is_stored {
            self.events.push(request.clone());
        }
        if covers_more {
            self.vanished_until
                .insert(request.pubkey, request.created_at);
            let is_target = |ev: &&Event| {
                ev.created_at <= request.created_at && is_gift_wrap_for(ev, &request.pubkey)
            };
            let wraps = self.events.iter().filter(is_target).map(|ev| ev.id);
            self.vanished_wraps.extend(wraps);
        }
        let vanished: Vec<bool> = self.events.iter().map(|ev| self.has_vanished(ev)).collect();
        let mut vanished = vanished.into_iter();
        self.events.retain(|_| vanished.next() != Some(true));
        WriteOutcome::Stored
    }

    fn erase_author(&mut self, pubkey: &Pubkey, kept: &[Id]) {
        self.events
            .retain(|ev| ev.pubkey != *pubkey || kept.contains(&ev.id));
    }

    fn erase_event(&mut self, id: &Id) {
        self.events.retain(|ev| ev.id != *id);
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

    fn is_stopped_by_limit(&self, filter: &Filter, now: u64) -> bool {
        let is_full = |limit| self.select(filter, now).len() as u64 == limit;
        !filter.is_empty_set() && filter.limit.is_some_and(is_full)
    }

    fn counted(&self, filters: &[Filter], now: u64) -> impl Iterator<Item = &Event> {
        self.events
            .iter()
            .filter(move |ev| alive(ev, now) && filters.iter().any(|f| f.matches(*ev)))
    }

    fn count(&self, filters: &[Filter], now: u64) -> u64 {
        self.counted(filters, now).count() as u64
    }

    fn hll(&self, filters: &[Filter], now: u64) -> Option<HyperLogLog> {
        let mut hll = HyperLogLog::for_filters(filters)?;
        self.counted(filters, now)
            .for_each(|ev| hll.add(&ev.pubkey));
        Some(hll)
    }
}

const KINDS: [u16; 14] = [
    0, 1, 1, 5, 5, 7, 62, 1059, 1059, 10002, 20001, 30023, 30023, 30024,
];
const TIMES: [u64; 8] = [0, 100, 101, 102, 103, 104, 500, u64::MAX];

const INDISTINCT_AUTHOR: Pubkey = [2; 32];

fn authors() -> impl Strategy<Value = Pubkey> {
    let mut similar = [1; 32];
    similar[15] = 9;
    let mut same_in_index = INDISTINCT_AUTHOR;
    same_in_index[16] = 9;
    prop_oneof![
        6 => Just([1; 32]),
        1 => Just(INDISTINCT_AUTHOR),
        1 => Just(same_in_index),
        2 => Just(similar),
    ]
}

fn count_is_exact(filters: &[Filter]) -> bool {
    let is_distinct = |author: &Pubkey| author[..16] != INDISTINCT_AUTHOR[..16];
    filters
        .iter()
        .all(|f| f.authors.iter().flatten().all(is_distinct))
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
    Recipient(Pubkey),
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
        2 => authors().prop_map(RawTag::Recipient),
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
    vec(raw, 1..80).prop_map(|raws| {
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
        let requests: Vec<Event> = events.iter().enumerate().map(vanish_request).collect();
        events.extend(requests);
        events
    })
}

fn vanish_request((n, ev): (usize, &Event)) -> Event {
    Event {
        id: make_id(1_000 + n, ev.id[0], ev.id[8]),
        kind: 62,
        ..ev.clone()
    }
}

fn pick_vanish_request(n: &Index, events: &[Event]) -> Event {
    let requests: Vec<&Event> = events.iter().filter(|ev| ev.kind == 62).collect();
    (*n.get(&requests)).clone()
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
        RawTag::Recipient(pubkey) => vec!["p".into(), hex(pubkey)],
        RawTag::Plain(name, value) => vec![name.to_string(), value.clone()],
        RawTag::Expiration(at) => vec!["expiration".into(), at.to_string()],
        RawTag::NoValue(name) => vec![name.to_string()],
    }
}

#[derive(Debug, Clone)]
enum Op {
    Write(Vec<Index>, usize),
    Vanish(Index, usize),
    BanAuthor(Pubkey, Vec<Index>),
    BanEvent(Index),
    CleanUp(usize),
    Tick,
}

fn ops() -> impl Strategy<Value = Vec<Op>> {
    vec(
        prop_oneof![
            6 => (vec(any::<Index>(), 1..24), select(vec![0, 5, 20, 60, BUDGET]))
                .prop_map(|(batch, budget)| Op::Write(batch, budget)),
            1 => (any::<Index>(), select(vec![0, 5, 20, 60, BUDGET]))
                .prop_map(|(request, budget)| Op::Vanish(request, budget)),
            1 => (authors(), vec(any::<Index>(), 0..4))
                .prop_map(|(author, kept)| Op::BanAuthor(author, kept)),
            1 => any::<Index>().prop_map(Op::BanEvent),
            2 => (0..30usize).prop_map(Op::CleanUp),
            1 => Just(Op::Tick),
        ],
        1..12,
    )
}

fn many_authors() -> impl Strategy<Value = Vec<Pubkey>> {
    (vec(authors(), 1..5), 4..12u8).prop_map(|(mut authors, without_events)| {
        authors.extend((0..without_events).map(|n| [100 + n; 32]));
        authors
    })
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
            1 => vec((select(b"tttTdeap".to_vec()), vec(tag_value, 0..5)), 1..3),
        ],
        (times(), times(), prop::option::weighted(0.5, 0..12u64)),
    );
    let latest_by_many_authors = (
        Just(None),
        many_authors().prop_map(Some),
        prop::option::weighted(0.5, vec(select(KINDS.to_vec()), 1..5)),
        prop_oneof![
            4 => Just(vec![]),
            1 => values().prop_map(|value| vec![(b't', vec![Ok(value)])]),
        ],
        prop_oneof![
            1 => (select(TIMES.to_vec()).prop_map(Some), times(), Just(None)),
            2 => (times(), times(), (1..20u64).prop_map(Some)),
        ],
    );
    vec(prop_oneof![2 => filter, 1 => latest_by_many_authors], 0..4)
}

fn build_filter(raw: RawFilter, events: &[Event]) -> Filter {
    let (ids, authors, kinds, tags, (since, until, limit)) = raw;
    let value_of = |value| match value {
        Ok(text) => String::into_bytes(text),
        Err(n) => hex(&Index::get(&n, events).id).into_bytes(),
    };
    let mut filter = Filter {
        ids: ids.map(|ids| ids.iter().map(|n| n.get(events).id).collect()),
        authors,
        kinds,
        since,
        until,
        limit,
        ..Default::default()
    };
    for (name, values) in tags {
        let values = values.into_iter().map(value_of);
        filter.tags.push(tag_condition(name, values));
    }
    filter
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
        refuses_wraps_by_time in prop::bool::weighted(0.3),
    ) {
        let mut options = options();
        if refuses_wraps_by_time {
            options.max_vanished_wraps = 0;
        }
        let t = TestStore::with(&options);
        let mut model = Model { refuses_wraps_by_time, ..Model::default() };
        let mut now = NOW;
        for op in ops {
            match op {
                Op::Write(batch, budget) => {
                    let batch: Vec<Event> =
                        batch.iter().map(|n| n.get(&events).clone()).collect();
                    let expected = batch.iter().map(|ev| model.write(ev, now)).collect();
                    let written = write_in_steps(&t.store, &batch, now, budget);
                    prop_assert_eq!(comparable(&batch, written), comparable(&batch, expected));
                }
                Op::Vanish(request, budget) => {
                    let request = pick_vanish_request(&request, &events);
                    if t.store.stats().unwrap().erasing_banned > 0 {
                        t.clean_all(now);
                    }
                    let expected = model.vanish(&request, now);
                    let written = request_vanish(&t.store, &request, &json(&request), now, budget);
                    let (outcome, cleaned) = written.unwrap();
                    prop_assert_eq!(outcome, expected);
                    prop_assert_eq!(cleaned.damaged, 0);
                }
                Op::BanAuthor(author, kept) => {
                    let kept: Vec<Id> = kept.iter().map(|n| n.get(&events).id).collect();
                    model.erase_author(&author, &kept);
                    t.store.erase_author(&author, &kept).unwrap();
                }
                Op::BanEvent(n) => {
                    let id = n.get(&events).id;
                    model.erase_event(&id);
                    t.store.erase_event(&id).unwrap();
                }
                Op::CleanUp(budget) => {
                    let cleaned = t.store.clean_up(now, budget).unwrap();
                    prop_assert!(cleaned.removed as usize <= budget.max(1));
                    prop_assert_eq!(cleaned.damaged, 0);
                }
                Op::Tick => now += 5,
            }
        }
        t.verify();
        for ev in events.iter().filter(|ev| alive(ev, now)) {
            let is_stored = model.events.iter().any(|stored| stored.id == ev.id);
            prop_assert_eq!(t.store.contains(&ev.id).unwrap(), is_stored);
        }

        for raw in filters {
            let filters: Vec<Filter> =
                raw.into_iter().map(|raw| build_filter(raw, &events)).collect();
            for filter in &filters {
                let got = query_ids(&t.store, vec![filter.clone()], now, usize::MAX);
                prop_assert_eq!(got, model.select(filter, now), "{:?}", filter);
            }
            let expected = model.query(&filters, now);
            let left_out = model.count(&filters, now) - expected.len() as u64;
            let mut efforts = HashSet::new();
            for budget in [1, budget, usize::MAX] {
                let (got, query) = finished_query(&t.store, filters.clone(), now, budget);
                prop_assert_eq!(&got, &expected, "ステップ上限 {}、{:?}", budget, &filters);
                match t.store.completeness(&query).unwrap() {
                    Completeness::Complete => prop_assert_eq!(left_out, 0, "{:?}", &filters),
                    Completeness::HasMore => prop_assert_ne!(left_out, 0, "{:?}", &filters),
                    Completeness::Unknown => {
                        let is_stopped = |filter| model.is_stopped_by_limit(filter, now);
                        prop_assert!(filters.iter().any(is_stopped), "{:?}", &filters);
                    }
                }

                let mut count = Count::new(filters.clone(), now);
                while t.store.count_step(&mut count, budget).unwrap() == Progress::More {}
                efforts.insert(count.effort());
                if count_is_exact(&filters) {
                    prop_assert_eq!(count.total(), model.count(&filters, now));
                    prop_assert_eq!(count.hll().cloned(), model.hll(&filters, now));
                }
            }
            prop_assert_eq!(efforts.len(), 1, "分割方法によって累計コストが変わった");
        }

        clean_all(&t.store, 2_000, 3);
        t.verify();
        let stats = t.store.stats().unwrap();
        prop_assert_eq!(stats.events, model.count(&[Filter::default()], 2_000));
        prop_assert_eq!((stats.removing, stats.vanishing), (0, 0));
        prop_assert_eq!(stats.erasing_banned, 0);
        prop_assert_eq!(stats.vanish_marks, model.vanished_until.len() as u64);
        prop_assert!(!refuses_wraps_by_time || stats.vanished_wraps == 0);
        prop_assert_eq!(t.entries("events"), stats.events);
    }
}

proptest! {
    #![proptest_config(config(512))]

    #[test]
    fn 走査中に更新しても整合性が保たれる(
        events in events(),
        initial in vec(any::<Index>(), 1..80),
        between in vec(
            (vec(any::<Index>(), 0..4), prop::option::weighted(0.1, any::<Index>()), 0..20usize),
            1..30,
        ),
        raw in raw_filters(),
        budget in 1..24usize,
    ) {
        let t = TestStore::new();
        let mut world = World::default();
        world.write(&t, &events, &initial, BUDGET);
        world.start();
        let filters: Vec<Filter> =
            raw.into_iter().map(|raw| build_filter(raw, &events)).collect();

        let mut query = Query::new(filters.clone(), NOW);
        let mut count = Count::new(filters.clone(), NOW);
        let mut got: Vec<Event> = Vec::new();
        let mut is_checked = false;
        let mut between = between.iter();
        while !query.is_done() || !count.is_done() {
            t.store
                .query_step(&mut query, budget, |rec| {
                    let ev = events.iter().find(|ev| ev.id == *rec.id()).unwrap();
                    assert_eq!(rec.json(), json(ev));
                    got.push(ev.clone());
                    ControlFlow::Continue(())
                })
                .unwrap();
            if query.is_done() && !is_checked {
                is_checked = true;
                let is_left_out = |id: &Id| {
                    let ev = events.iter().find(|ev| ev.id == *id).unwrap();
                    filters.iter().any(|f| f.matches(ev)) && got.iter().all(|got| got.id != *id)
                };
                match t.store.completeness(&query).unwrap() {
                    Completeness::Complete => {
                        prop_assert!(!world.always.iter().any(is_left_out), "{:?}", &filters);
                    }
                    Completeness::HasMore => {
                        prop_assert!(world.stored().iter().any(is_left_out), "{:?}", &filters);
                    }
                    Completeness::Unknown => {}
                }
            }
            t.store.count_step(&mut count, budget).unwrap();
            if let Some((batch, request, write_budget)) = between.next() {
                world.write(&t, &events, batch, *write_budget);
                if let Some(request) = request {
                    let request = pick_vanish_request(request, &events);
                    world.vanish(&t, &request, *write_budget);
                }
                t.store.clean_up(NOW, *write_budget).unwrap();
            }
        }

        let ids: HashSet<Id> = got.iter().map(|ev| ev.id).collect();
        prop_assert_eq!(ids.len(), got.len(), "同一イベントを重複返却した");
        for ev in &got {
            prop_assert!(filters.iter().any(|f| f.matches(ev)));
        }
        if let [filter] = filters.as_slice() {
            prop_assert!(got.is_sorted_by_key(order), "{:?}", filter);
            prop_assert!(filter.limit.is_none_or(|limit| got.len() as u64 <= limit));
        }
        for ev in events.iter().filter(|ev| world.always.contains(&ev.id)) {
            let is_within = |filter: &Filter| {
                let earlier = events.iter().filter(|other| {
                    world.ever.contains(&other.id)
                        && filter.matches(*other)
                        && order(other) < order(ev)
                });
                filter.matches(ev) && filter.limit.is_none_or(|n| (earlier.count() as u64) < n)
            };
            if filters.iter().any(is_within) {
                prop_assert!(ids.contains(&ev.id), "削除されなかったイベントが欠落している");
            }
        }
        if count_is_exact(&filters) {
            let matching = |ids: &HashSet<Id>| {
                let is_match = |ev: &&Event| filters.iter().any(|f| f.matches(*ev));
                let found = events.iter().filter(|ev| ids.contains(&ev.id)).filter(is_match);
                found.count() as u64
            };
            prop_assert!(count.total() >= matching(&world.always));
            prop_assert!(count.total() <= matching(&world.ever));
        }
        t.verify();
    }
}

#[derive(Default)]
struct World {
    model: Model,
    always: HashSet<Id>,
    ever: HashSet<Id>,
}

impl World {
    fn write(&mut self, t: &TestStore, events: &[Event], batch: &[Index], budget: usize) {
        let batch: Vec<Event> = batch.iter().map(|n| n.get(events).clone()).collect();
        for ev in &batch {
            self.model.write(ev, NOW);
            self.note_stored();
        }
        write_in_steps(&t.store, &batch, NOW, budget);
    }

    fn vanish(&mut self, t: &TestStore, request: &Event, budget: usize) {
        let expected = self.model.vanish(request, NOW);
        self.note_stored();
        assert_eq!(t.vanish(request, budget).0, expected);
    }

    fn note_stored(&mut self) {
        let stored = self.stored();
        self.always.retain(|id| stored.contains(id));
        self.ever.extend(stored);
    }

    fn start(&mut self) {
        self.always = self.stored();
        self.ever = self.stored();
    }

    fn stored(&self) -> HashSet<Id> {
        self.model.events.iter().map(|ev| ev.id).collect()
    }
}
