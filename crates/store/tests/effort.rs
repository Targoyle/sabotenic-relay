mod common;

use std::ops::ControlFlow;

use common::*;
use proptest::collection::vec;
use proptest::prelude::*;
use sabotenic_proto::{Event, Filter, Pubkey, TagFilter};
use sabotenic_store::{Count, Progress, Query, Record, Store};

const RECORDS: u8 = 20;
const TAGS: usize = 500;
const HEAVIEST_ITEM: u64 = 700;

fn key_sharing_its_head_with_a_neighbor(n: u16) -> [u8; 32] {
    let mut out = [0; 32];
    out[..2].copy_from_slice(&(n / 2).to_be_bytes());
    out[31] = u8::from(n % 2 == 1);
    out
}

fn numbers(most: u16) -> impl Strategy<Value = Vec<u16>> {
    prop_oneof![
        1 => Just(vec![]),
        4 => vec(0..8u16, 1..12),
        2 => (1..most).prop_map(|count| (0..count).rev().collect()),
        2 => vec(0..most, 1..usize::from(most)),
    ]
}

fn keys(most: u16) -> impl Strategy<Value = Option<Vec<[u8; 32]>>> {
    let to_keys = |numbers: Vec<u16>| {
        let keys = numbers.into_iter();
        keys.map(key_sharing_its_head_with_a_neighbor).collect()
    };
    prop::option::weighted(0.5, numbers(most).prop_map(to_keys))
}

fn conditions() -> impl Strategy<Value = Vec<TagFilter>> {
    let condition = (prop::sample::select(b"deptT".to_vec()), numbers(40));
    let to_values = |numbers: Vec<u16>| numbers.into_iter().map(|n| n.to_string().into_bytes());
    prop_oneof![
        1 => Just(vec![]),
        1 => vec(
            condition.prop_map(move |(name, numbers)| tag_condition(name, to_values(numbers))),
            1..4,
        ),
    ]
}

fn filters() -> impl Strategy<Value = Vec<Filter>> {
    let time = || prop::option::weighted(0.2, 0..3u64);
    let filter = (
        prop::option::weighted(0.1, keys(40)),
        keys(90),
        prop::option::weighted(0.6, numbers(90)),
        conditions(),
        (time(), time(), prop::option::weighted(0.3, 0..3u64)),
    );
    let to_filter = |(ids, authors, kinds, tags, (since, until, limit)): (
        Option<Option<Vec<_>>>,
        Option<Vec<Pubkey>>,
        _,
        _,
        (_, _, _),
    )| Filter {
        ids: ids.flatten(),
        authors,
        kinds,
        tags,
        since,
        until,
        limit,
        search: None,
    };
    vec(filter.prop_map(to_filter), 0..5)
}

fn without_probe(filter: &Filter) -> Filter {
    Filter {
        since: None,
        limit: filter.limit.filter(|limit| *limit == 0),
        ..filter.clone()
    }
}

fn finish_query(store: &Store, filters: Vec<Filter>, budget: usize) -> u64 {
    let mut query = Query::new(filters, NOW);
    let mut before = 0;
    assert_eq!(query.effort(), 0);
    while !query.is_done() {
        let progress = store.query_step(&mut query, budget, |_| ControlFlow::Continue(()));
        check_step(progress.unwrap(), query.effort() - before, budget);
        before = query.effort();
    }
    before
}

fn finish_count(store: &Store, filters: Vec<Filter>, budget: usize) -> u64 {
    let mut count = Count::new(filters, NOW);
    let mut before = 0;
    assert_eq!(count.effort(), 0);
    while !count.is_done() {
        let progress = store.count_step(&mut count, budget);
        check_step(progress.unwrap(), count.effort() - before, budget);
        before = count.effort();
    }
    before
}

fn check_step(progress: Progress, added: u64, budget: usize) {
    let budget = budget as u64;
    if progress == Progress::More {
        assert!(added >= budget, "{added} は {budget} に満たない");
    }
    assert!(
        added <= budget.saturating_add(HEAVIEST_ITEM),
        "{added} は {budget} を大きく超える"
    );
}

proptest! {
    #![proptest_config(ProptestConfig {
        failure_persistence: None,
        ..ProptestConfig::with_cases(256)
    })]

    #[test]
    fn 事前計算した範囲数は実際に開く数と一致し先行走査で完了すればそれより少ない(all in vec(filters(), 8)) {
        let empty = TestStore::new();
        for filters in all {
            let opened = finish_query(&empty.store, filters.clone(), usize::MAX);
            prop_assert!(opened <= Query::sources_needed(&filters) as u64);
            let without_probe: Vec<Filter> = filters.iter().map(without_probe).collect();
            let opened = finish_query(&empty.store, without_probe.clone(), usize::MAX);
            prop_assert_eq!(opened, Query::sources_needed(&without_probe) as u64);
            let opened = finish_count(&empty.store, filters.clone(), usize::MAX);
            prop_assert_eq!(opened, Count::sources_needed(&filters) as u64);
        }
    }
}

#[test]
fn 累計コストはステップごとに_budget_と見合い分割方法に依存しない() {
    let t = TestStore::new();
    let events: Vec<Event> = (1..=RECORDS)
        .map(|n| with_many_tags(event(n, n % 3, 1, u64::from(n), &[&["d", "x"]]), TAGS))
        .collect();
    t.write_many(&events);

    let unmatched = (0..500).map(|n| format!("none-{n}").into_bytes());
    let mut heavy = tag_filter(b'd', &["x"]);
    heavy.tags.push(tag_condition(b't', unmatched));
    let by_author = Filter {
        authors: Some((0..64).map(|author| [author; 32]).collect()),
        kinds: Some((0..64).collect()),
        ..Default::default()
    };
    let some = Filter {
        limit: Some(5),
        ..Default::default()
    };
    let probed_first = Filter {
        authors: Some((1..=10).map(|author| [author; 32]).collect()),
        kinds: Some(vec![1]),
        limit: Some(20),
        ..Default::default()
    };
    for filters in [
        vec![heavy.clone()],
        vec![by_author.clone()],
        vec![probed_first.clone()],
        vec![some.clone(), heavy, probed_first, by_author, some],
    ] {
        let at_once = finish_query(&t.store, filters.clone(), usize::MAX);
        let counted_at_once = finish_count(&t.store, filters.clone(), usize::MAX);
        assert!(at_once > Query::sources_needed(&filters) as u64);
        for budget in [1, 7, 100, 512] {
            let in_steps = finish_query(&t.store, filters.clone(), budget);
            assert_eq!(in_steps, at_once, "ステップ上限 {budget}");
            let in_steps = finish_count(&t.store, filters.clone(), budget);
            assert_eq!(in_steps, counted_at_once, "ステップ上限 {budget}");
        }
    }
}

#[test]
fn コールバックで中断しても累計コストは単調増加する() {
    let t = TestStore::new();
    for n in 1..=5u8 {
        t.write(&event(n, 1, 1, 100, &[]));
    }
    let mut query = Query::new(vec![Filter::default()], NOW);
    let mut before = 0;
    loop {
        let stop_at_each = |_: &Record<'_>| ControlFlow::Break(());
        let progress = t.store.query_step(&mut query, 1_000, stop_at_each);
        if progress.unwrap() == Progress::Done {
            break;
        }
        let added = query.effort() - before;
        assert!((1..10).contains(&added), "{added}");
        before = query.effort();
    }
}
