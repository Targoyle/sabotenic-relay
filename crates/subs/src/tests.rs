use std::{cmp::Ordering, collections::BTreeMap};

use proptest::{collection::vec, option, prelude::*};
use sabotenic_proto::{Event, Filter, TagFilter};

use super::*;
use crate::cost::steps_during;

impl<K: Copy + Eq + Hash> SubIndex<K> {
    fn check(&self) {
        for part in self.parts() {
            part.check(|key| self.hashing.hash_one(key));
        }
        if let Some(vacating) = &self.vacating {
            for key in vacating.part.keys() {
                assert_eq!(
                    self.current.values_of(self.hashing.hash_one(&key), &key),
                    None
                );
            }
        }
        assert!(self.memory_in_use() <= self.memory_usage());
        let tolerated = self.tolerated_free_bytes;
        assert!(self.vacating.is_some() || !self.current.is_sparse(tolerated));
    }

    fn check_released(&self) {
        self.check();
        assert_eq!(
            (self.len(), self.filter_count(), self.term_count()),
            (0, 0, 0)
        );
        assert_eq!(self.memory_usage(), size_of::<Self>());
        assert_eq!(self.memory_in_use(), size_of::<Self>());
    }

    fn term_count(&self) -> usize {
        self.parts().map(Part::term_count).sum()
    }

    fn with_settings(kept_hash_bits: u32, tolerated_free_bytes: usize) -> Self {
        let mut terms_hashing = SecretSeeded::new();
        terms_hashing.kept_bits = kept_hash_bits;
        let mut index = Self::new();
        index.hashing.kept_bits = kept_hash_bits;
        index.current = Part::new(terms_hashing);
        index.tolerated_free_bytes = tolerated_free_bytes;
        index
    }

    fn matched(&mut self, event: &impl EventView) -> Vec<K>
    where
        K: Ord,
    {
        let mut out = Vec::new();
        self.find_matches(event, &mut out);
        out.sort_unstable();
        out
    }
}

fn event() -> Event {
    Event {
        id: [1; 32],
        pubkey: [2; 32],
        created_at: 100,
        kind: 1,
        tags: vec![],
        content: String::new(),
        sig: [0; 64],
    }
}

fn with_tags(tags: &[(&str, &str)]) -> Event {
    Event {
        tags: tags
            .iter()
            .map(|(name, value)| vec![name.to_string(), value.to_string()])
            .collect(),
        ..event()
    }
}

fn tag(name: u8, values: &[&str]) -> TagFilter {
    TagFilter {
        name,
        values: values.iter().map(|v| v.as_bytes().to_vec()).collect(),
    }
}

fn kinds(kinds: &[u16]) -> Filter {
    Filter {
        kinds: Some(kinds.to_vec()),
        ..Default::default()
    }
}

fn authors(authors: &[u8]) -> Filter {
    Filter {
        authors: Some(authors.iter().map(|&n| [n; 32]).collect()),
        ..Default::default()
    }
}

#[test]
fn readme_の使い方の例() {
    let mut index: SubIndex<(u32, u32)> = SubIndex::new();
    index.insert((1, 0), &[kinds(&[1])]);
    let mut matched = Vec::new();
    index.find_matches(&event(), &mut matched);
    assert_eq!(matched, [(1, 0)]);
    index.remove(&(1, 0));
    assert!(index.is_empty());
}

#[test]
fn 項目ごとに一致する() {
    let mut index = SubIndex::new();
    let ids = |ids: &[u8]| Filter {
        ids: Some(ids.iter().map(|&n| [n; 32]).collect()),
        ..Default::default()
    };
    let tags = |tags: Vec<TagFilter>| Filter {
        tags,
        ..Default::default()
    };
    index.insert(1, &[ids(&[9, 1])]);
    index.insert(2, &[ids(&[9])]);
    index.insert(3, &[authors(&[2])]);
    index.insert(4, &[authors(&[1])]);
    index.insert(5, &[tags(vec![tag(b'p', &["x", "y"])])]);
    index.insert(6, &[tags(vec![tag(b'P', &["x"])])]);
    index.insert(7, &[tags(vec![tag(b'p', &["x"]), tag(b'e', &["z", "w"])])]);
    index.insert(8, &[tags(vec![tag(b'p', &["x"]), tag(b'e', &["w"])])]);
    index.insert(9, &[kinds(&[0, 1])]);
    index.insert(10, &[kinds(&[0])]);
    index.insert(11, &[Filter::default()]);
    index.check();
    assert_eq!(
        index.matched(&with_tags(&[("p", "x"), ("e", "z")])),
        [1, 3, 5, 7, 9, 11]
    );
    assert_eq!(index.len(), 11);
    assert_eq!(index.filter_count(), 11);
}

#[test]
fn 載せた項目のほかの条件も確認する() {
    let mut index = SubIndex::new();
    let mut base = Filter {
        ids: Some(vec![[1; 32]]),
        authors: Some(vec![[2; 32], [3; 32]]),
        kinds: Some(vec![1]),
        tags: vec![tag(b't', &["a"])],
        since: Some(100),
        until: Some(100),
        ..Default::default()
    };
    base.limit = Some(0);
    let variants = [
        base.clone(),
        Filter {
            authors: Some(vec![[3; 32]]),
            ..base.clone()
        },
        Filter {
            kinds: Some(vec![2]),
            ..base.clone()
        },
        Filter {
            tags: vec![tag(b't', &["b"])],
            ..base.clone()
        },
        Filter {
            since: Some(101),
            until: None,
            ..base.clone()
        },
        Filter {
            since: None,
            until: Some(99),
            ..base
        },
    ];
    for (key, filter) in variants.into_iter().enumerate() {
        index.insert(key, &[filter]);
    }
    index.check();
    assert_eq!(index.matched(&with_tags(&[("t", "a")])), [0]);
}

#[test]
fn 同じキーの登録は置き換えになる() {
    let mut index = SubIndex::new();
    let new = |values| Inserted {
        values,
        replaced_values: None,
    };
    assert_eq!(index.insert("a", &[authors(&[2, 3]), kinds(&[1])]), new(3));
    assert_eq!(index.insert("b", &[authors(&[2])]), new(1));
    assert_eq!(index.matched(&event()), ["a", "b"]);

    let replaced = index.insert("a", &[authors(&[3, 4])]);
    assert_eq!((replaced.values, replaced.replaced_values), (2, Some(3)));
    index.check();
    assert_eq!((index.len(), index.filter_count()), (2, 2));
    assert_eq!(index.matched(&event()), ["b"]);

    let replaced = index.insert("b", &[]);
    assert_eq!((replaced.values, replaced.replaced_values), (0, Some(1)));
    index.check();
    assert_eq!((index.len(), index.filter_count()), (2, 1));
    assert_eq!(index.matched(&event()), [""; 0]);
}

#[test]
fn 取り除くと一致しなくなり_メモリも返す() {
    let mut index = SubIndex::new();
    index.insert(1, &[authors(&[2])]);
    index.insert(2, &[authors(&[2]), kinds(&[1])]);
    assert!(index.contains(&1));
    assert_eq!(index.remove(&1), Some(1));
    assert!(!index.contains(&1));
    assert_eq!(index.values_of(&1), None);
    assert_eq!(index.remove(&1), None);
    index.check();
    assert_eq!(index.matched(&event()), [2]);
    assert_eq!(index.remove(&2), Some(2));
    index.check_released();
    assert_eq!(index.matched(&event()), [0; 0]);
}

#[test]
fn 決して一致しないフィルターは載せない() {
    let mut index = SubIndex::new();
    let never = [
        authors(&[]),
        kinds(&[]),
        Filter {
            ids: Some(vec![]),
            ..Default::default()
        },
        Filter {
            tags: vec![tag(b'p', &["x"]), tag(b'e', &[])],
            ..Default::default()
        },
        Filter {
            since: Some(2),
            until: Some(1),
            ..Default::default()
        },
    ];
    index.insert(1, &never);
    assert_eq!((index.len(), index.filter_count()), (1, 0));
    assert_eq!(index.term_count(), 0);
    assert_eq!(index.matched(&with_tags(&[("p", "x")])), [0; 0]);

    index.insert(2, &[never[0].clone(), kinds(&[1]), never[1].clone()]);
    index.check();
    assert_eq!((index.len(), index.filter_count()), (2, 1));
    assert_eq!(index.matched(&event()), [2]);
    index.remove(&1);
    index.remove(&2);
    index.check_released();
}

#[test]
fn 一つの購読の中で何度一致してもキーは一回だけ() {
    let mut index = SubIndex::new();
    let p = |values: &[&str]| Filter {
        tags: vec![tag(b'p', values)],
        ..Default::default()
    };
    index.insert(
        1,
        &[
            authors(&[2, 2, 2]),
            kinds(&[1, 1]),
            Filter::default(),
            p(&["x", "y", "x"]),
            p(&["y"]),
            p(&["y"]),
        ],
    );
    index.check();
    let ev = with_tags(&[("p", "x"), ("p", "y"), ("p", "x"), ("p", "y")]);
    for _ in 0..3 {
        assert_eq!(index.matched(&ev), [1]);
    }
}

#[test]
fn 結果は_out_の末尾に足す() {
    let mut index = SubIndex::new();
    index.insert(5, &[Filter::default()]);
    let mut out = vec![9];
    index.find_matches(&event(), &mut out);
    index.find_matches(&event(), &mut out);
    assert_eq!(out, [9, 5, 5]);
}

#[test]
fn 同じフィルターを持つ多数の購読() {
    let mut index = SubIndex::new();
    let filter = Filter {
        kinds: Some(vec![1, 6]),
        ..authors(&[2, 3, 4])
    };
    for key in 0..5000u32 {
        index.insert(key, std::slice::from_ref(&filter));
    }
    assert_eq!(index.term_count(), 3);
    index.check();
    assert_eq!(index.matched(&event()), (0..5000).collect::<Vec<_>>());
    let peak = index.memory_usage();

    for key in (0..5000).filter(|key| key % 100 != 0) {
        assert_eq!(index.remove(&key), Some(5));
    }
    index.check();
    assert_eq!(
        index.matched(&event()),
        (0..5000).step_by(100).collect::<Vec<_>>()
    );
    assert!(index.memory_usage() < peak - 5000 * 3 * 12);

    for key in (0..5000).step_by(100) {
        assert_eq!(index.remove(&key), Some(5));
    }
    index.check_released();
}

#[test]
fn 空いた場所を使い直すので_入れ替えを続けてもメモリは増えない() {
    let mut index = SubIndex::new();
    let filters = |n: u32| {
        [Filter {
            authors: Some((0..20).map(|i| [((n * 7 + i) % 251) as u8; 32]).collect()),
            tags: vec![tag(b't', &["a", &n.to_string()])],
            ..Default::default()
        }]
    };
    let mut early = 0;
    for n in 0..20_000 {
        index.insert(n, &filters(n));
        if n >= 100 {
            index.remove(&(n - 100));
        }
        if n == 2_000 {
            early = index.memory_usage();
        }
    }
    index.check();
    assert_eq!(index.len(), 100);
    assert!(index.memory_usage() <= early * 11 / 10);
}

#[test]
fn 値の数は載せる前に数えた数と同じで_一致しないフィルターは数えない() {
    let mut filter = Filter {
        ids: Some(vec![[1; 32]; 2]),
        authors: Some(vec![[1; 32]; 3]),
        kinds: Some(vec![1, 1, 2, 3]),
        tags: vec![tag(b'e', &["a"; 5]), tag(b'p', &["a", "b"])],
        ..Default::default()
    };
    filter.limit = Some(500);
    let filters = [filter, Filter::default(), authors(&[]), kinds(&[7])];
    assert_eq!(count_values(&filters), (2 + 3 + 4 + 5 + 2) + 1 + 1);
    assert_eq!(count_values(&[]), 0);

    let mut index = SubIndex::new();
    assert_eq!(index.insert(1, &filters).values, 18);
    assert_eq!(index.values_of(&1), Some(18));
    assert_eq!(index.remove(&1), Some(18));
}

fn numbered(numbers: impl Iterator<Item = usize>) -> TagFilter {
    TagFilter {
        name: b'p',
        values: numbers.map(|n| format!("v{n}").into_bytes()).collect(),
    }
}

fn numbered_event(numbers: impl Iterator<Item = usize>) -> Event {
    Event {
        tags: numbers
            .map(|n| vec!["p".to_string(), format!("v{n}")])
            .collect(),
        ..event()
    }
}

#[test]
fn 値が五千個ずつのフィルターとイベントでも_値どうしの総当たりをしない() {
    const VALUES: usize = 5000;
    const FILTERS: usize = 20;
    let mut index = SubIndex::new();
    index.insert(
        0,
        &[Filter {
            tags: vec![numbered(0..VALUES * 2)],
            since: Some(u64::MAX),
            ..Default::default()
        }],
    );
    for key in 1..=FILTERS {
        index.insert(
            key,
            &[Filter {
                tags: vec![numbered((0..VALUES).map(|n| n * 2))],
                ..authors(&[2])
            }],
        );
    }
    let ev = numbered_event((0..VALUES).map(|n| n * 2 + 1));
    let steps = steps_during(|| assert_eq!(index.matched(&ev), [0; 0]));
    let walked_postings = FILTERS + VALUES;
    assert_eq!(steps, walked_postings + FILTERS * VALUES);
}

#[test]
fn 片方の値が少なければ_多いほうを数え上げない() {
    const VALUES: usize = 5000;
    let mut index = SubIndex::new();
    index.insert(
        1,
        &[Filter {
            tags: vec![numbered(0..VALUES)],
            ..authors(&[2])
        }],
    );
    let few_in_event = steps_during(|| {
        index.matched(&numbered_event(4999..5000));
    });
    assert!(few_in_event < 20, "{few_in_event}");

    index.insert(
        2,
        &[Filter {
            tags: vec![numbered(7..8)],
            ..authors(&[2])
        }],
    );
    index.insert(
        1,
        &[Filter {
            tags: vec![numbered(0..VALUES)],
            since: Some(u64::MAX),
            ..authors(&[2])
        }],
    );
    let few_in_filter = steps_during(|| {
        assert_eq!(index.matched(&numbered_event(0..VALUES)), [2]);
    });
    assert!(few_in_filter < 5, "{few_in_filter}");
}

#[derive(Debug, Clone, Copy, Default)]
struct Load {
    values: usize,
    filters: usize,
    subs: usize,
    long_value_bytes: usize,
}

impl Load {
    fn of(filters: &[Filter]) -> Self {
        let long_values = (filters.iter().flat_map(|f| &f.tags).flat_map(|t| &t.values))
            .map(|value| value.len() + 16)
            .filter(|&bytes| bytes > 37 + 16);
        Self {
            values: count_values(filters),
            filters: filters.len(),
            subs: 1,
            long_value_bytes: long_values.sum(),
        }
    }

    fn add(&mut self, other: Self) {
        self.values += other.values;
        self.filters += other.filters;
        self.subs += other.subs;
        self.long_value_bytes += other.long_value_bytes;
    }

    fn subtract(&mut self, other: Self) {
        self.values -= other.values;
        self.filters -= other.filters;
        self.subs -= other.subs;
        self.long_value_bytes -= other.long_value_bytes;
    }

    fn guide(&self) -> usize {
        160 * self.values + 256 * self.filters + 128 * self.subs + self.long_value_bytes
    }

    fn most_in_any_order(&self, tolerated_free_bytes: usize) -> usize {
        TIMES_THE_GUIDE_IN_ANY_ORDER * self.guide() + tolerated_free_bytes + SMALL_FIXED_COST
    }
}

const SMALL_FIXED_COST: usize = 2048;
const TIMES_THE_GUIDE_IN_ANY_ORDER: usize = 5;

type Shape = (&'static str, fn(usize) -> Vec<Filter>);

const SHAPES: [Shape; 8] = [
    ("すべて違う値", |n| distinct_values(n, 500)),
    ("二つの購読が同じ値", |n| {
        distinct_values(n / 2, 500)
    }),
    ("値が一つ", |n| distinct_values(n, 1)),
    ("大きい購読が一つ", |n| match n {
        0 => distinct_values(0, 5000),
        _ => distinct_values(n + 5000, 1),
    }),
    ("確認だけに使う値", |n| {
        vec![Filter {
            tags: distinct_values(n, 500).remove(0).tags,
            ..authors(&[2])
        }]
    }),
    ("条件ごとに短い値", |n| {
        one_value_per_condition(n, 37)
    }),
    ("条件ごとに長い値", |n| {
        one_value_per_condition(n, 200)
    }),
    ("大小の混ざった共通の値", |n| {
        let len = if n.is_multiple_of(10) { 2000 } else { n % 7 };
        vec![Filter {
            tags: vec![numbered((0..len).map(|i| (n * 31 + i * 7) % 3000))],
            ..Default::default()
        }]
    }),
];

fn distinct_values(n: usize, count: usize) -> Vec<Filter> {
    vec![Filter {
        tags: vec![numbered(n * count..(n + 1) * count)],
        ..Default::default()
    }]
}

fn one_value_per_condition(n: usize, digits: usize) -> Vec<Filter> {
    let names = (b'a'..=b'z').chain(b'A'..=b'Z');
    let value = format!("{n:0digits$}");
    vec![
        Filter {
            tags: names.map(|name| tag(name, &[&value])).collect(),
            ..authors(&[2])
        },
        kinds(&[n as u16]),
        Filter::default(),
    ]
}

#[test]
fn 登録だけならメモリは_readme_の目安に収まり_詰め直しも起きない() {
    for (shape, filters_for) in SHAPES {
        let mut index = SubIndex::new();
        let mut load = Load::default();
        for n in 0..300 {
            let filters = filters_for(n);
            load.add(Load::of(&filters));
            index.insert(n, &filters);
            let (used, guide) = (index.memory_usage(), load.guide() + SMALL_FIXED_COST);
            assert!(used <= guide, "{shape} {n}: {used} > {guide}");
            assert!(index.vacating.is_none(), "{shape} {n}");
        }
        index.check();
    }
}

type RemovalOrder = (&'static str, fn(usize, usize) -> usize);

const REMOVAL_ORDERS: [RemovalOrder; 4] = [
    ("古い順", |call, _| call),
    ("新しい順", |call, subs| subs - 1 - call),
    ("飛び飛び", |call, subs| call * 7 % subs),
    (
        "新しい順の途中で最も古いもの",
        |call, subs| match call.cmp(&(subs * 3 / 4)) {
            Ordering::Less => subs - 1 - call,
            Ordering::Equal => 0,
            Ordering::Greater => subs - call,
        },
    ),
];

#[test]
fn どの順に外しても_メモリは残った値に見合う量に戻る() {
    const SUBS: usize = 601;
    for (shape, filters_for) in SHAPES {
        for (order, removed_at) in REMOVAL_ORDERS {
            let mut index = SubIndex::new();
            let mut load = Load::default();
            for n in 0..SUBS {
                let filters = filters_for(n);
                load.add(Load::of(&filters));
                index.insert(n, &filters);
            }
            for call in 0..SUBS - 1 {
                let n = removed_at(call, SUBS);
                load.subtract(Load::of(&filters_for(n)));
                assert!(index.remove(&n).is_some());
                let used = index.memory_usage();
                let most = load.most_in_any_order(TOLERATED_FREE_BYTES);
                assert!(used <= most, "{shape} {order} {call}: {used} > {most}");
                let in_use = index.memory_in_use();
                let guide = load.guide() + SMALL_FIXED_COST;
                assert!(
                    in_use <= guide,
                    "{shape} {order} {call}: {in_use} > {guide}"
                );
            }
            index.check();
            assert_eq!(index.len(), 1);
            let last = removed_at(SUBS - 1, SUBS);
            assert_eq!(index.remove(&last), Some(count_values(&filters_for(last))));
            index.check_released();
        }
    }
}

#[test]
fn 長い値が空き場所を隠していても_外したあとのメモリは残った値に見合う() {
    const SHORT: usize = 20_000;
    const KEPT: usize = 1000;
    const LONG: usize = 200;
    let long_value = |n: usize| {
        let value = format!("{n}-").repeat(20_000);
        [Filter {
            tags: vec![tag(b't', &[&value])],
            ..Default::default()
        }]
    };
    let mut index = SubIndex::new();
    for n in 0..SHORT {
        index.insert(n, &distinct_values(n, 1));
    }
    for n in 0..LONG {
        index.insert(SHORT + n, &long_value(n));
    }
    for n in KEPT..SHORT {
        index.remove(&n);
    }
    let one = Load::of(&distinct_values(0, 1));
    let mut load = Load::default();
    (0..KEPT).for_each(|_| load.add(one));
    for n in 0..LONG {
        index.remove(&(SHORT + n));
    }
    index.check();
    let (used, most) = (
        index.memory_usage(),
        load.most_in_any_order(TOLERATED_FREE_BYTES),
    );
    assert!(used <= most, "{used} > {most}");
}

#[test]
fn 大量に入れて少しだけ残しても_正しく動き_メモリも戻る() {
    const SUBS: usize = 20_000;
    let is_kept = |n: &usize| n.is_multiple_of(1000);
    let mut index = SubIndex::new();
    for n in 0..SUBS {
        index.insert(n, &distinct_values(n, 10));
    }
    let peak = index.memory_usage();
    let one_of_each = numbered_event((0..SUBS).step_by(500).map(|n| n * 10 + 3));
    let mut seen_in_two_parts = 0;
    for n in (0..SUBS).filter(|n| !is_kept(n)) {
        assert_eq!(index.remove(&n), Some(10));
        if index.vacating.is_some() && n % 100 == 1 {
            seen_in_two_parts += 1;
            let expected: Vec<usize> = (0..SUBS)
                .step_by(500)
                .filter(|kept| *kept > n || is_kept(kept))
                .collect();
            assert_eq!(index.matched(&one_of_each), expected);
            assert!(expected.iter().all(|key| index.values_of(key) == Some(10)));
            index.check();
        }
    }
    assert!(seen_in_two_parts > 10, "{seen_in_two_parts}");

    let kept: Vec<usize> = (0..SUBS).filter(is_kept).collect();
    index.check();
    assert_eq!((index.len(), index.filter_count()), (20, 20));
    assert_eq!(index.matched(&one_of_each), kept);
    let left = index.memory_usage();
    assert!(left < peak / 100 + TOLERATED_FREE_BYTES, "{peak} -> {left}");

    let replaced = index.insert(kept[1], &distinct_values(1, 7));
    assert_eq!((replaced.values, replaced.replaced_values), (7, Some(10)));
    assert_eq!(index.values_of(&kept[1]), Some(7));
    index.insert(SUBS, &[Filter::default()]);
    assert_eq!(index.values_of(&SUBS), Some(1));
    index.check();
    let expected: Vec<usize> = (kept.iter().copied())
        .filter(|n| *n != kept[1])
        .chain([SUBS])
        .collect();
    assert_eq!(index.matched(&one_of_each), expected);
    for key in kept.iter().chain([&SUBS]) {
        assert!(index.remove(key).is_some());
        assert!(!index.contains(key));
    }
    index.check_released();
}

#[test]
fn 詰め直しの途中で置き換えても_購読は一つのまま() {
    const SUBS: usize = 3000;
    let mut index = SubIndex::new();
    for n in 0..SUBS {
        index.insert(n, &distinct_values(n, 10));
    }
    let mut removed = 0;
    while index.vacating.is_none() {
        index.remove(&removed);
        removed += 1;
    }
    let last = SUBS - 1;
    let event = numbered_event([last * 10, SUBS * 10].into_iter());
    assert_eq!(index.matched(&event), [last]);
    let replaced = index.insert(last, &distinct_values(SUBS, 10));
    assert_eq!((replaced.values, replaced.replaced_values), (10, Some(10)));
    index.check();
    assert_eq!(index.len(), SUBS - removed);
    assert_eq!(index.matched(&event), [last]);
    assert_eq!(index.matched(&numbered_event(last * 10..SUBS * 10)), [0; 0]);
}

#[test]
fn 使用中の量で受け入れを止めても_確保する量はその上限の三倍に収まる() {
    const LIMIT: usize = 2 << 20;
    for (shape, filters_for) in SHAPES {
        let mut index = SubIndex::new();
        let (mut oldest, mut next) = (0, 0);
        for round in 1..8 {
            while index.memory_in_use() < LIMIT && next < 200_000 * round {
                index.insert(next, &filters_for(next));
                next += 1;
                let used = index.memory_usage();
                assert!(used <= 3 * LIMIT, "{shape} {round}: {used}");
            }
            for _ in 0..index.len() * round / 8 {
                index.remove(&oldest);
                oldest += 1;
                let used = index.memory_usage();
                assert!(used <= 3 * LIMIT, "{shape} {round}: {used}");
            }
        }
    }
}

#[derive(Debug)]
struct PackedRecord {
    bytes: Vec<u8>,
}

impl PackedRecord {
    fn new(event: &Event) -> Self {
        let mut bytes = Vec::new();
        bytes.extend(event.kind.to_be_bytes());
        bytes.extend(event.created_at.to_be_bytes());
        bytes.extend(event.id);
        bytes.extend(event.pubkey);
        for (name, value) in event.indexed_tags() {
            bytes.push(name);
            bytes.extend((value.len() as u16).to_be_bytes());
            bytes.extend(value);
        }
        Self { bytes }
    }

    fn part<const N: usize>(&self, start: usize) -> &[u8; N] {
        self.bytes[start..].first_chunk().unwrap()
    }
}

impl EventView for PackedRecord {
    fn id(&self) -> &[u8; 32] {
        self.part(10)
    }

    fn pubkey(&self) -> &[u8; 32] {
        self.part(42)
    }

    fn created_at(&self) -> u64 {
        u64::from_be_bytes(*self.part(2))
    }

    fn kind(&self) -> u16 {
        u16::from_be_bytes(*self.part(0))
    }

    fn indexed_tags(&self) -> impl Iterator<Item = (u8, &[u8])> {
        let mut rest = &self.bytes[74..];
        std::iter::from_fn(move || {
            let (&[name, high, low], after) = rest.split_first_chunk()?;
            let (value, next) = after.split_at(usize::from(u16::from_be_bytes([high, low])));
            rest = next;
            Some((name, value))
        })
    }
}

#[test]
fn 保存の記録のような別の形のイベントでも同じ答えになる() {
    let hex = "ab".repeat(32);
    let ev = with_tags(&[("p", &hex), ("t", ""), ("title", "x"), ("e", "z")]);
    let record = PackedRecord::new(&ev);
    assert!(record.indexed_tags().eq(ev.indexed_tags()));
    let mut index = SubIndex::new();
    let one_tag = |name, value: &str| Filter {
        tags: vec![tag(name, &[value])],
        ..Default::default()
    };
    index.insert(1, &[one_tag(b'p', &hex)]);
    index.insert(2, &[one_tag(b't', "")]);
    index.insert(3, &[one_tag(b'e', "x")]);
    index.insert(4, &[authors(&[2]), kinds(&[0])]);
    assert_eq!(index.matched(&record), [1, 2, 4]);
}

fn bytes32(limit: u8) -> impl Strategy<Value = [u8; 32]> {
    (0..limit).prop_map(|n| [n; 32])
}

fn kind() -> impl Strategy<Value = u16> {
    prop_oneof![0..6u16, 0..80u16, Just(30023), Just(65535)]
}

fn tag_name() -> impl Strategy<Value = u8> {
    prop::sample::select(b"eptE".as_slice())
}

fn tag_value() -> impl Strategy<Value = String> {
    let hex = |n: u8| format!("{n:02x}").repeat(32);
    prop_oneof![
        4 => (0..5u8).prop_map(|n| n.to_string()),
        4 => (0xa8..0xadu8).prop_map(hex),
        1 => (0xa8..0xadu8).prop_map(move |n| hex(n).to_uppercase()),
        1 => (0xa8..0xadu8).prop_map(move |n| hex(n)[..63].to_string()),
        1 => Just(String::new()),
    ]
}

fn event_strategy(tags: usize) -> impl Strategy<Value = Event> {
    let tag = prop_oneof![
        8 => (tag_name(), tag_value())
            .prop_map(|(name, value)| vec![(name as char).to_string(), value]),
        1 => Just(vec!["p".to_string()]),
        1 => Just(vec!["title".to_string(), "0".to_string()]),
    ];
    (bytes32(8), bytes32(8), 0..10u64, kind(), vec(tag, 0..tags)).prop_map(
        |(id, pubkey, created_at, kind, tags)| Event {
            id,
            pubkey,
            created_at,
            kind,
            tags,
            ..event()
        },
    )
}

fn filter_strategy(size: usize) -> impl Strategy<Value = Filter> {
    let tag = (tag_name(), vec(tag_value(), 0..size)).prop_map(|(name, values)| TagFilter {
        name,
        values: values.into_iter().map(String::into_bytes).collect(),
    });
    (
        option::weighted(0.2, vec(bytes32(8), 0..size)),
        option::weighted(0.4, vec(bytes32(8), 0..size)),
        option::weighted(0.5, vec(kind(), 0..size)),
        prop_oneof![2 => Just(vec![]), 3 => vec(tag, 0..4)],
        option::weighted(0.2, 0..10u64),
        option::weighted(0.2, 0..10u64),
        option::of(0..3u64),
    )
        .prop_map(|(ids, authors, kinds, tags, since, until, limit)| {
            let mut filter = Filter {
                ids,
                authors,
                kinds,
                tags,
                since,
                until,
                ..Default::default()
            };
            filter.limit = limit;
            filter
        })
}

#[derive(Debug, Clone)]
enum Op {
    Insert(u8, Vec<Filter>),
    Remove(u8),
    KeepOneIn(u8),
    Match(Event),
}

fn ops(keys: u8, size: usize, len: usize) -> impl Strategy<Value = Vec<Op>> {
    let op = prop_oneof![
        40 => (0..keys, vec(filter_strategy(size), 0..4)).prop_map(|(k, f)| Op::Insert(k, f)),
        20 => (0..keys).prop_map(Op::Remove),
        1 => (2..20u8).prop_map(Op::KeepOneIn),
        40 => event_strategy(size * 2).prop_map(Op::Match),
    ];
    vec(op, 0..len)
}

const WHOLE_HASH: u32 = !0;
const TWO_BITS_OF_HASH: u32 = 0b11;

struct Compared {
    index: SubIndex<u8>,
    model: BTreeMap<u8, Vec<Filter>>,
    load: Load,
}

impl Compared {
    fn insert(&mut self, key: u8, filters: Vec<Filter>) -> Result<(), TestCaseError> {
        let inserted = self.index.insert(key, &filters);
        self.load.add(Load::of(&filters));
        prop_assert_eq!(inserted.values, count_values(&filters));
        let replaced = self.model.insert(key, filters);
        if let Some(replaced) = &replaced {
            self.load.subtract(Load::of(replaced));
        }
        prop_assert_eq!(
            inserted.replaced_values,
            replaced.as_deref().map(count_values)
        );
        self.check()
    }

    fn remove(&mut self, key: u8) -> Result<(), TestCaseError> {
        let removed = self.index.remove(&key);
        let expected = self.model.remove(&key);
        if let Some(expected) = &expected {
            self.load.subtract(Load::of(expected));
        }
        prop_assert_eq!(removed, expected.as_deref().map(count_values));
        self.check()
    }

    fn find_matches(&mut self, event: &Event) -> Result<(), TestCaseError> {
        let expected: Vec<u8> = (self.model.iter())
            .filter(|(_, filters)| filters.iter().any(|f| f.matches(event)))
            .map(|(key, _)| *key)
            .collect();
        let mut matched = Vec::new();
        let steps = steps_during(|| matched = self.index.matched(event));
        prop_assert_eq!(&matched, &expected);
        let values = self.load.values;
        prop_assert!(steps <= values, "{} > {}", steps, values);
        prop_assert_eq!(self.index.matched(&PackedRecord::new(event)), expected);
        self.check()
    }

    fn check(&self) -> Result<(), TestCaseError> {
        let Self { index, model, load } = self;
        index.check();
        prop_assert_eq!(index.len(), model.len());
        for (key, filters) in model {
            prop_assert_eq!(index.values_of(key), Some(count_values(filters)));
        }
        let live = model.values().flatten().filter(|f| !f.is_empty_set());
        prop_assert_eq!(index.filter_count(), live.count());

        let used = index.memory_usage();
        let most = load.most_in_any_order(index.tolerated_free_bytes);
        prop_assert!(used <= most, "{} > {}", used, most);
        let (in_use, guide) = (index.memory_in_use(), load.guide() + SMALL_FIXED_COST);
        prop_assert!(in_use <= guide, "{} > {}", in_use, guide);
        Ok(())
    }
}

fn compare_with_brute_force(
    ops: Vec<Op>,
    kept_hash_bits: u32,
    tolerated_free_bytes: usize,
) -> Result<(), TestCaseError> {
    let mut compared = Compared {
        index: SubIndex::with_settings(kept_hash_bits, tolerated_free_bytes),
        model: BTreeMap::new(),
        load: Load::default(),
    };
    for op in ops {
        match op {
            Op::Insert(key, filters) => compared.insert(key, filters)?,
            Op::Remove(key) => compared.remove(key)?,
            Op::KeepOneIn(step) => {
                let keys: Vec<u8> = compared.model.keys().copied().collect();
                for key in keys.into_iter().filter(|key| key % step != 0) {
                    compared.remove(key)?;
                }
            }
            Op::Match(event) => compared.find_matches(&event)?,
        }
    }
    let keys: Vec<u8> = compared.model.keys().copied().collect();
    for key in keys {
        compared.remove(key)?;
    }
    prop_assert_eq!(compared.load.values, 0);
    compared.index.check_released();
    Ok(())
}

fn tolerated_free_bytes() -> impl Strategy<Value = usize> {
    prop_oneof![Just(0), Just(1024), Just(TOLERATED_FREE_BYTES)]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]

    #[test]
    fn 総当たりと同じ答えになり_手間もメモリも値の総数に見合う(
        ops in ops(12, 5, 60),
        tolerated in tolerated_free_bytes(),
    ) {
        compare_with_brute_force(ops, WHOLE_HASH, tolerated)?;
    }

    #[test]
    fn ハッシュ値が何度も一致しても総当たりと同じ答えになる(
        ops in ops(12, 5, 60),
        tolerated in tolerated_free_bytes(),
    ) {
        compare_with_brute_force(ops, TWO_BITS_OF_HASH, tolerated)?;
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(100))]

    #[test]
    fn 購読と値が多くても総当たりと同じ答えになる(
        ops in ops(200, 25, 400),
        tolerated in tolerated_free_bytes(),
    ) {
        compare_with_brute_force(ops, WHOLE_HASH, tolerated)?;
    }
}
