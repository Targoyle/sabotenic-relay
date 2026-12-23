use std::{cmp::Ordering, collections::BTreeMap};

use proptest::{collection::vec, option, prelude::*};
use sabotenic_proto::{Event, Filter, TagFilter};

use super::*;
use crate::cost::{copies_during, steps_during, update_steps_during};

impl<K: Copy + Eq + Hash> SubIndex<K> {
    fn check(&self) {
        let key_hash = |key: &K| self.hashing.hash_one(key);
        let moving = self.vacating.as_ref().and_then(|v| v.moving.as_ref());
        let drafts: Vec<&Draft> = (self.insertions.values().map(|insertion| &insertion.draft))
            .chain(moving.map(|moving| &moving.draft))
            .collect();
        self.current.check(key_hash, &drafts);
        if let Some(vacating) = &self.vacating {
            vacating.part.check(key_hash, &[]);
            for key in vacating.part.keys() {
                assert_eq!(self.current.values_of(key_hash(&key), &key), None);
            }
            assert!(!self.is_tidy);
        }
        let insertions_heap = self.insertions.values().map(|i| i.draft.heap_bytes());
        assert_eq!(self.insertions_heap_bytes, insertions_heap.sum::<usize>());
        let restarted = self.insertions.values().filter(|i| i.is_restarted);
        assert_eq!(self.restarted_insertions, restarted.count());
        assert!(self.memory_in_use() <= self.memory_usage());
        assert!(self.memory_of_live_subs() <= self.memory_in_use());
        if self.is_tidy {
            assert!(self.vacating.is_none() && !self.current.has_dying_subs());
            let tolerated = Pace::USUAL.tolerated_free_bytes;
            assert!(
                self.restarted_insertions > 0
                    || self.is_empty()
                    || !self.current.is_worth_vacating(tolerated)
            );
        }
    }

    fn with_settings(kept_hash_bits: u32, pace: Pace) -> Self {
        let mut terms_hashing = SecretSeeded::new();
        terms_hashing.kept_bits = kept_hash_bits;
        let mut index = Self::new();
        index.hashing.kept_bits = kept_hash_bits;
        index.current = Part::new(terms_hashing);
        index.pace = pace;
        index
    }

    fn check_released(&mut self) {
        self.tidy_up();
        self.check();
        assert_eq!(
            (self.len(), self.filter_count(), self.term_count()),
            (0, 0, 0)
        );
        assert_eq!(self.memory_usage(), size_of::<Self>());
        assert_eq!(self.memory_in_use(), size_of::<Self>());
    }

    fn tidy_up(&mut self) {
        while self.tidy(1000) {}
    }

    fn term_count(&self) -> usize {
        self.parts().map(Part::term_count).sum()
    }

    fn hidden_values(&self) -> usize {
        self.parts().map(Part::hidden_values).sum()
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
fn readme_の使用例() {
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
fn 登録項目の他の条件も検査する() {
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
fn 同一キーの登録は置換になる() {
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
fn 削除すると一致しなくなりメモリも解放される() {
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
fn 一致不可能なフィルターは登録しない() {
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
fn 同一購読内で複数一致してもキーは一度のみ返す() {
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
fn 結果は_out_の末尾に追加する() {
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
    index.tidy_up();
    index.check();
    assert!(index.memory_usage() < peak - 5000 * 3 * 12);

    for key in (0..5000).step_by(100) {
        assert_eq!(index.remove(&key), Some(5));
    }
    index.check_released();
}

#[test]
fn 空きスロットを再利用するため入れ替えを続けてもメモリは増加しない() {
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
fn 値数は登録前のカウントと一致し一致不可能なフィルターは計上しない() {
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
fn 値が五千個ずつのフィルターとイベントでも値どうしを総当たりしない() {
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
fn 片側の値数が少なければ多い側を走査しない() {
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

    fn most_when_tidy(&self, pace: Pace) -> usize {
        TIMES_THE_GUIDE_WHEN_TIDY * self.guide() + pace.tolerated_free_bytes + SMALL_FIXED_COST
    }

    fn most_in_any_order(&self, pace: Pace) -> usize {
        TIMES_THE_GUIDE_IN_ANY_ORDER * self.guide()
            + pace.tolerated_free_bytes
            + pace.tolerated_backlog_bytes.min(1 << 40)
            + SMALL_BACKLOG
    }
}

const SMALL_FIXED_COST: usize = 4096;
const CHUNK_DIRECTORY_BYTES_PER_THOUSAND_VALUES: usize = 55;
const SMALL_BACKLOG: usize = 64 * 1024;
const TIMES_THE_GUIDE_WHEN_TIDY: usize = 2;
const TIMES_THE_GUIDE_IN_ANY_ORDER: usize = 5;
const WITHOUT_TOLERATED_BACKLOG: Pace = Pace {
    tolerated_backlog_bytes: 0,
    ..Pace::USUAL
};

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
            let tolerated = Pace::USUAL.tolerated_free_bytes;
            assert!(!index.current.is_worth_vacating(tolerated), "{shape} {n}");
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
fn どの順で削除してもメモリは残存値に見合う量に戻る() {
    const SUBS: usize = 601;
    for (shape, filters_for) in SHAPES {
        for (order, removed_at) in REMOVAL_ORDERS {
            for (pace, tidies) in [(Pace::USUAL, true), (WITHOUT_TOLERATED_BACKLOG, false)] {
                let mut index = SubIndex::with_settings(WHOLE_HASH, pace);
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
                    let most = if tidies {
                        index.tidy_up();
                        load.most_when_tidy(pace)
                    } else {
                        load.most_in_any_order(pace)
                    };
                    let used = index.memory_usage();
                    assert!(used <= most, "{shape} {order} {call}: {used} > {most}");
                    let in_use = index.memory_of_live_subs();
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
}

#[test]
fn 長い値が空きスロットを塞いでいても削除後のメモリは残存値に見合う() {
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
    index.tidy_up();
    index.check();
    let (used, most) = (index.memory_usage(), load.most_when_tidy(Pace::USUAL));
    assert!(used <= most, "{used} > {most}");
}

#[test]
fn 大量登録後に少数のみ残しても正しく動作しメモリも戻る() {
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
    index.tidy_up();
    index.check();
    assert_eq!((index.len(), index.filter_count()), (20, 20));
    assert_eq!(index.matched(&one_of_each), kept);
    let left = index.memory_usage();
    assert!(
        left < peak / 100 + Pace::USUAL.tolerated_free_bytes,
        "{peak} -> {left}"
    );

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
fn コンパクション途中で置換しても購読は単一のまま() {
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
fn 使用中メモリ量で受け入れを制限しても確保量は上限の三倍に収まる() {
    const LIMIT: usize = 8 << 20;
    for (shape, filters_for) in SHAPES {
        for (tidy_steps, most) in [(0, 3 * LIMIT), (1000, 3 * LIMIT / 2)] {
            let mut index = SubIndex::new();
            let (mut oldest, mut next) = (0, 0);
            for round in 1..8 {
                while index.memory_in_use() < LIMIT && next < 200_000 * round {
                    index.insert(next, &filters_for(next));
                    index.tidy(tidy_steps);
                    next += 1;
                    let used = index.memory_usage();
                    assert!(used <= most, "{shape} {round}: {used} > {most}");
                }
                for _ in 0..index.len() * round / 8 {
                    index.remove(&oldest);
                    index.tidy(tidy_steps);
                    oldest += 1;
                    let used = index.memory_usage();
                    assert!(used <= most, "{shape} {round}: {used} > {most}");
                }
            }
        }
    }
}

#[test]
fn 上乗せを止めても使用中メモリ量で制限すれば確保量は上限の三倍に収まる() {
    const LIMIT: usize = 4 << 20;
    const STEPS: usize = 500;
    const TIDIES_BEFORE_REFUSAL: usize = 8;
    for calls_per_tidy in [1, 100, usize::MAX] {
        for first_shape in 0..2 {
            let mut index = SubIndex::tidied_by_caller();
            let (mut next, mut calls, mut most) = (0, 0, 0);
            for turn in 0..SHAPES.len() {
                let (_, filters_for) = SHAPES[(first_shape + turn * 3) % SHAPES.len()];
                let mut subscribed = Vec::new();
                let mut after_call = |index: &mut SubIndex<usize>| {
                    calls += 1;
                    if calls % calls_per_tidy == 0 {
                        index.tidy(STEPS);
                    }
                    most = most.max(index.memory_usage());
                };
                loop {
                    let mut tidies = 0;
                    while index.memory_in_use() >= LIMIT
                        && tidies < TIDIES_BEFORE_REFUSAL
                        && index.tidy(STEPS)
                    {
                        tidies += 1;
                    }
                    if index.memory_in_use() < LIMIT {
                        index.insert(next, &filters_for(next));
                        subscribed.push(next);
                        next += 1;
                        after_call(&mut index);
                    } else if tidies < TIDIES_BEFORE_REFUSAL {
                        break;
                    }
                }
                for key in subscribed {
                    index.remove(&key);
                    after_call(&mut index);
                }
            }
            assert!(most > LIMIT, "{first_shape} {calls_per_tidy}: {most}");
            assert!(most <= 3 * LIMIT, "{first_shape} {calls_per_tidy}: {most}");
        }
    }
}

#[test]
fn 上乗せを止めると解除と照合では何も進めず使用中の量に計上し続ける() {
    const SUBS: usize = 40;
    let surcharges = [
        (SubIndex::new(), true),
        (SubIndex::tidied_by_caller(), false),
    ];
    for (mut index, is_surcharged) in surcharges {
        for key in 0..SUBS {
            index.insert(key, &distinct_large_values(key));
        }
        let before = index.memory_in_use();
        let ev = event_for_all(SUBS);
        let spent = update_steps_during(|| {
            for key in 1..SUBS {
                assert_eq!(index.remove(&key), Some(LARGE));
                assert_eq!(index.matched(&ev).len(), SUBS - key);
            }
        });
        if is_surcharged {
            assert!(spent > SUBS * LARGE, "{spent}");
            continue;
        }
        assert_eq!(spent, 0);
        index.check();
        let in_use = index.memory_in_use();
        assert!(in_use.abs_diff(before) < 4096, "{before} -> {in_use}");

        let filters = distinct_values(1_000_000, 500);
        let spent = update_steps_during(|| {
            index.insert(SUBS, &filters);
        });
        let building = most_steps_to_build(&filters);
        assert!((2 * 500..=building + 2 * 501).contains(&spent), "{spent}");
        assert!(index.tidy(0));
        index.tidy_up();
        index.check();
        let in_use = index.memory_in_use();
        assert!(in_use < before / SUBS * 2, "{before} -> {in_use}");
    }
}

fn has_room_after_tidying(index: &mut SubIndex<usize>, limit: usize, steps: usize) -> bool {
    while index.memory_in_use() >= limit && index.tidy(steps) {}
    index.memory_in_use() < limit
}

#[test]
fn クリーンアップ待ちが多くても使用中メモリ量で制限すれば確保量は上限の三倍に収まる() {
    const LIMIT: usize = 8 << 20;
    let shared_values = |author: u8| {
        vec![Filter {
            tags: vec![numbered(0..5000)],
            ..authors(&[author])
        }]
    };
    let one_long_value = |n: usize| {
        let value = format!("{n}-{}", "x".repeat(100_000));
        vec![Filter {
            tags: vec![tag(b't', &[&value])],
            ..Default::default()
        }]
    };
    for tidy_steps in [0, 500] {
        let mut index = SubIndex::new();
        for n in 0..200 {
            index.insert(20_000 + n, &shared_values(2));
        }
        assert!(index.memory_in_use() < LIMIT);
        let before = index.memory_in_use();
        for n in 0..200 {
            index.remove(&(20_000 + n));
            let in_use = index.memory_in_use();
            assert!(in_use <= before + 4096, "{n}: {before} -> {in_use}");
        }
        let mut n = 0;
        while index.memory_in_use() < LIMIT {
            index.insert(30_000 + n, &one_long_value(n));
            index.tidy(tidy_steps);
            n += 1;
            let used = index.memory_usage();
            assert!(used <= 3 * LIMIT + (4 << 20), "{tidy_steps} {n}: {used}");
        }
        index.tidy_up();
        let in_use = index.memory_in_use();
        assert!(in_use < LIMIT * 11 / 10, "{tidy_steps}: {in_use}");
    }
}

#[test]
fn 上限まで登録した購読を全削除した後クリーンアップを進めながら同数再登録できる() {
    const LIMIT: usize = 1 << 20;
    const STEPS: usize = 500;
    type Insert = fn(&mut SubIndex<usize>, usize, &[Filter]);
    let ways: [(&str, Insert); 2] = [
        ("一度に", |index, key, filters| {
            index.insert(key, filters);
        }),
        ("少しずつ", |index, key, filters| {
            while index.insert_some(key, filters, STEPS).is_none() {}
        }),
    ];
    for (way, insert) in ways {
        for values in [1, 30, 1500] {
            let mut index = SubIndex::new();
            let mut fill = |first_key: usize| {
                let mut count = 0;
                while has_room_after_tidying(&mut index, LIMIT, STEPS) {
                    insert(
                        &mut index,
                        first_key + count,
                        &distinct_values(count, values),
                    );
                    count += 1;
                }
                for key in first_key..first_key + count {
                    assert!(index.remove(&key).is_some());
                }
                count
            };
            let fit = fill(0);
            for round in 1..5 {
                let again = fill(round * 100_000);
                assert!(again >= fit, "{way} {values} {round}: {again} < {fit}");
            }
        }
    }
}

const LARGE: usize = 5000;

fn index_of_large_subs(subs: usize) -> SubIndex<usize> {
    let mut index = SubIndex::new();
    for key in 0..subs {
        index.insert(key, &distinct_large_values(key));
    }
    index
}

fn distinct_large_values(key: usize) -> Vec<Filter> {
    let values = numbered(key * LARGE..(key + 1) * LARGE);
    vec![Filter {
        tags: vec![values],
        ..Default::default()
    }]
}

fn event_for_all(subs: usize) -> Event {
    numbered_event((0..subs).map(|key| (key + 1) * LARGE - 1))
}

#[test]
fn 大きい購読を削除するとクリーンアップ完了前から一致せず完了後に使用中メモリ量も戻る() {
    const SUBS: usize = 8;
    let mut index = index_of_large_subs(SUBS - 1);
    let before = index.memory_in_use();
    index.insert(SUBS - 1, &distinct_large_values(SUBS - 1));
    let usage = index.memory_usage();

    assert_eq!(index.remove(&(SUBS - 1)), Some(LARGE));
    assert!(index.memory_usage() > usage * 9 / 10);
    let ev = event_for_all(SUBS);
    let left: Vec<usize> = (0..SUBS - 1).collect();
    let mut slices = 0;
    loop {
        assert_eq!(index.matched(&ev), left);
        assert!(!index.contains(&(SUBS - 1)));
        assert_eq!((index.len(), index.filter_count()), (SUBS - 1, SUBS - 1));
        let estimate = index.memory_of_live_subs();
        assert!(estimate < before * 11 / 10, "{before} -> {estimate}");
        let in_use = index.memory_in_use();
        assert!(in_use <= usage, "{usage} -> {in_use}");
        index.check();
        if !index.tidy(500) {
            break;
        }
        slices += 1;
    }
    assert!(slices >= LARGE / 500 / 2, "{slices}");
    let in_use = index.memory_in_use();
    assert!(
        in_use.abs_diff(before) < before / 20,
        "{before} -> {in_use}"
    );
}

#[test]
fn 大きい購読の移行途中でも照合と解除と置換が正しい() {
    const SUBS: usize = 40;
    let mut index = index_of_large_subs(SUBS);
    for key in (0..SUBS).filter(|key| key % 4 != 0) {
        index.remove(&key);
    }
    let ev = event_for_all(SUBS + 1);
    let mut left: Vec<usize> = (0..SUBS).step_by(4).collect();
    let (mut interrupted, mut slices_in_move) = (0, 0);
    while index.tidy(700) {
        index.check();
        assert_eq!(index.matched(&ev), left);
        let moving = index.vacating.as_ref().and_then(|v| v.moving.as_ref());
        let Some(from) = moving.map(|moving| moving.from_sub) else {
            continue;
        };
        slices_in_move += 1;
        if slices_in_move % 20 != 10 {
            continue;
        }
        let key = index.vacating.as_ref().unwrap().part.subs[from].key;
        interrupted += 1;
        if interrupted % 2 == 0 {
            assert_eq!(index.remove(&key), Some(LARGE));
            left.retain(|other| *other != key);
        } else {
            let replaced = index.insert(key, &distinct_large_values(SUBS));
            assert_eq!(replaced.replaced_values, Some(LARGE));
        }
        index.check();
        assert_eq!(index.matched(&ev), left);
    }
    assert!(interrupted >= 2, "{interrupted} {slices_in_move}");
    index.check();
    assert_eq!(index.matched(&ev), left);
}

#[test]
fn 段階的に登録する購読は完了まで未登録として扱い完了時に置換される() {
    let mut index = index_of_large_subs(2);
    let ev = event_for_all(3);
    let new = distinct_large_values(2);

    assert_eq!(index.insert_some(1, &new, 100), None);
    assert_eq!(index.insert_some(7, &new, 100), None);
    assert_eq!((index.len(), index.filter_count()), (2, 2));
    assert!(!index.contains(&7));
    let mut calls = 1;
    let inserted = loop {
        assert_eq!(index.matched(&ev), [0, 1]);
        index.check();
        calls += 1;
        if let Some(inserted) = index.insert_some(1, &new, 100) {
            break inserted;
        }
    };
    assert_eq!(
        (inserted.values, inserted.replaced_values),
        (LARGE, Some(LARGE))
    );
    assert!(calls >= 2 * LARGE / 100, "{calls}");
    index.check();
    assert_eq!(index.matched(&event_for_all(2)), [0]);
    assert_eq!(index.matched(&ev), [0, 1]);

    assert_eq!(index.remove(&7), None);
    index.tidy_up();
    index.check();
    let (in_use, expected) = (
        index.memory_in_use(),
        index_of_large_subs(2).memory_in_use(),
    );
    assert!(in_use.abs_diff(expected) < 1024, "{in_use} {expected}");
    let whole = index.insert_some(7, &new, usize::MAX);
    assert_eq!(whole.map(|inserted| inserted.values), Some(LARGE));
    assert_eq!(index.matched(&ev), [0, 1, 7]);
}

#[test]
fn 段階的登録の途中でコンパクションが始まってもやり直して登録できる() {
    const SUBS: usize = 40;
    let mut index = index_of_large_subs(SUBS);
    let new = distinct_large_values(SUBS);
    for _ in 0..70 {
        assert_eq!(index.insert_some(SUBS, &new, 100), None);
    }
    let mut removed = 0;
    while index.restarted_insertions == 0 {
        assert_eq!(index.remove(&removed), Some(LARGE));
        removed += 1;
        while index.restarted_insertions == 0 && index.tidy(100) {}
    }
    assert!(index.vacating.is_some());
    index.check();
    while index.insert_some(SUBS, &new, 100).is_none() {
        index.check();
    }
    index.tidy_up();
    index.check();
    let expected: Vec<usize> = (removed..=SUBS).collect();
    assert_eq!(index.matched(&event_for_all(SUBS + 1)), expected);
}

const STEPS_PER_VALUE_INSERTED: usize = 2;
const VALUES_SORTED_PER_STEP: usize = 16;

fn most_steps_to_build(filters: &[Filter]) -> usize {
    let values = count_values(filters);
    STEPS_PER_VALUE_INSERTED * values + values / VALUES_SORTED_PER_STEP + 2 * filters.len()
}

fn most_calls_to_insert(filters: &[Filter], steps: usize) -> usize {
    let attempts = 2;
    attempts * (most_steps_to_build(filters).div_ceil(steps / 2) + 1)
}

#[test]
fn 他の購読の登録と解除が続いても分割登録は決まった回数以内に完了する() {
    const STEPS: usize = 100;
    const CHURNED: usize = 16;
    let filters = distinct_large_values(0);
    let churned: Vec<Vec<Filter>> = (0..CHURNED)
        .map(|n| distinct_values(n + 1000, 200))
        .collect();
    let most_calls = most_calls_to_insert(&filters, STEPS);
    for pace in [Pace::USUAL, WITHOUT_TOLERATED_BACKLOG] {
        for keys_inserted_together in [1, 3] {
            let mut index = SubIndex::with_settings(WHOLE_HASH, pace);
            let mut finished_after = vec![None; keys_inserted_together];
            let (mut compactions, mut was_vacating) = (0, false);
            for call in 1..=most_calls {
                for (key, finished) in finished_after.iter_mut().enumerate() {
                    if finished.is_none() && index.insert_some(key, &filters, STEPS).is_some() {
                        *finished = Some(call);
                    }
                }
                let mut watch = |index: &SubIndex<usize>| {
                    let is_vacating = index.vacating.is_some();
                    compactions += usize::from(is_vacating && !was_vacating);
                    was_vacating = is_vacating;
                };
                for (key, filters) in (100..).zip(&churned) {
                    index.insert(key, filters);
                    watch(&index);
                }
                for key in 100..100 + CHURNED {
                    index.remove(&key);
                    watch(&index);
                }
            }
            let setting = (pace.tolerated_backlog_bytes, keys_inserted_together);
            assert!(
                finished_after.iter().all(Option::is_some),
                "{setting:?} {most_calls}: {finished_after:?}, {compactions}"
            );
            assert!(compactions > 0, "{setting:?}");
            index.check();
            let expected: Vec<usize> = (0..keys_inserted_together).collect();
            assert_eq!(index.matched(&event_for_all(1)), expected);
        }
    }
}

#[test]
fn やり直した分割登録がある間はコンパクションを延期し完了か取り消しで再開する() {
    const SMALL_SUBS: usize = 50_000;
    let filters = distinct_large_values(0);
    let most_when_compacted = {
        let mut load = Load::of(&filters);
        load.add(Load::of(&filters));
        load.most_when_tidy(Pace::USUAL)
    };
    for is_canceled in [false, true] {
        let mut index = index_of_large_subs(1);
        let resubscribe = |index: &mut SubIndex<usize>| {
            for n in 0..SMALL_SUBS {
                index.insert(100 + n, &distinct_values(100_000 + n, 1));
            }
            let peak = index.memory_usage();
            for n in 0..SMALL_SUBS {
                index.remove(&(100 + n));
            }
            index.tidy_up();
            index.check();
            peak
        };
        assert_eq!(index.insert_some(1, &filters, 100), None);
        resubscribe(&mut index);
        assert_eq!(index.restarted_insertions, 1);

        let peak = resubscribe(&mut index);
        assert!(peak > 2 * most_when_compacted);
        let (usage, in_use) = (index.memory_usage(), index.memory_in_use());
        assert!(usage > peak / 2, "{peak} -> {usage}");
        assert!(in_use < most_when_compacted, "{in_use}");
        assert!(resubscribe(&mut index) < peak * 11 / 10);

        if is_canceled {
            assert_eq!(index.remove(&1), None);
        } else {
            while index.insert_some(1, &filters, 100).is_none() {}
        }
        assert!(index.tidy(0));
        index.tidy_up();
        index.check();
        let left = index.memory_usage();
        assert!(left < most_when_compacted, "{peak} -> {left}");
    }
}

const MOST_STEPS_TO_RELEASE_A_CHUNK: usize = 200;

fn most_steps_inserting_in_slices(
    index: &mut SubIndex<usize>,
    key: usize,
    filters: &[Filter],
    steps: usize,
) -> (usize, Inserted) {
    let mut most = 0;
    loop {
        let mut inserted = None;
        let spent = update_steps_during(|| inserted = index.insert_some(key, filters, steps));
        most = most.max(spent);
        if let Some(inserted) = inserted {
            return (most, inserted);
        }
    }
}

#[test]
fn 分割登録のどの呼び出しも指定した処理コストを超えない() {
    const SUBS: usize = 40;
    const REPLACED: usize = 4;
    let sorting = LARGE / VALUES_SORTED_PER_STEP;
    for steps in [2, 50, 500] {
        let mut index = index_of_large_subs(SUBS);
        for key in REPLACED..SUBS {
            index.remove(&key);
        }
        for key in 0..REPLACED {
            let filters = distinct_large_values(SUBS + key);
            let (most, inserted) = most_steps_inserting_in_slices(&mut index, key, &filters, steps);
            assert_eq!(inserted.replaced_values, Some(LARGE));
            let limit = steps + 2 * sorting + MOST_STEPS_TO_RELEASE_A_CHUNK;
            assert!(most <= limit, "{steps}: {most} > {limit}");
        }
        index.check();
    }
}

#[test]
fn 値の多い購読を分割登録で置き換えても最後の呼び出しに解放を上乗せしない() {
    const STEPS: usize = 50;
    for (pace, replaced) in [(Pace::USUAL, 100_000), (WITHOUT_TOLERATED_BACKLOG, LARGE)] {
        let mut index = SubIndex::with_settings(WHOLE_HASH, pace);
        index.insert(1, &distinct_values(0, replaced));
        let few = [kinds(&[1])];
        let (most, inserted) = most_steps_inserting_in_slices(&mut index, 1, &few, STEPS);
        assert_eq!(inserted.replaced_values, Some(replaced));
        let limit = STEPS + MOST_STEPS_TO_RELEASE_A_CHUNK;
        assert!(most <= limit, "{replaced}: {most} > {limit}");
        index.check();
        assert_eq!(index.matched(&event()), [1]);
        assert!(index.tidy(0));
        index.tidy_up();
        assert!(index.memory_usage() < 2 * Pace::USUAL.tolerated_free_bytes);
    }
}

#[test]
fn 多数の分割登録が同時に進んだあとも残った購読に見合う量だけを使用中に数える() {
    const STARTED: usize = 1000;
    let filters = distinct_values(0, 1);
    let one = Load::of(&filters);
    for finishes in [false, true] {
        let mut index = SubIndex::new();
        let mut load = Load::default();
        for key in 0..STARTED {
            assert_eq!(index.insert_some(key, &filters, 2), None);
            load.add(one);
        }
        for key in 1..STARTED {
            if finishes {
                while index.insert_some(key, &filters, 100).is_none() {}
            }
            assert_eq!(index.remove(&key).is_some(), finishes);
            load.subtract(one);
            let (in_use, guide) = (index.memory_of_live_subs(), load.guide() + SMALL_FIXED_COST);
            assert!(in_use <= guide, "{finishes} {key}: {in_use} > {guide}");
        }
        index.tidy_up();
        index.check();
        let (in_use, guide) = (index.memory_in_use(), load.guide() + SMALL_FIXED_COST);
        assert!(in_use <= guide, "{finishes}: {in_use} > {guide}");
        let (used, most) = (index.memory_usage(), load.most_when_tidy(Pace::USUAL));
        assert!(used <= most, "{finishes}: {used} > {most}");
    }
}

#[test]
fn 値の多い購読を削除した直後でも空いた語のビットテーブルを使用中に数えない() {
    const SUBS: usize = 400;
    const VALUES: usize = 500;
    let kept = distinct_values(SUBS * VALUES, 1);
    let mut index = SubIndex::tidied_by_caller();
    index.insert(SUBS, &kept);
    for key in 0..SUBS {
        index.insert(key, &distinct_values(key, VALUES));
    }
    for key in 0..SUBS {
        index.remove(&key);
    }
    while index.current.has_dying_subs() {
        index.tidy(1);
    }
    index.check();
    let tolerated = Pace::USUAL.tolerated_free_bytes;
    assert!(index.current.is_worth_vacating(tolerated));
    let of_chunks = SUBS * VALUES / 1000 * CHUNK_DIRECTORY_BYTES_PER_THOUSAND_VALUES;
    let guide = Load::of(&kept).guide() + SMALL_FIXED_COST + of_chunks;
    let in_use = index.memory_in_use();
    assert!(in_use <= guide, "{in_use} > {guide}");
}

#[test]
fn 途中でフィルターを変更して段階的登録しても整合性が保たれる() {
    let mut index = SubIndex::new();
    let variants = [
        distinct_large_values(0),
        vec![],
        one_value_per_condition(1, 5),
        vec![authors(&[1, 2, 3]), kinds(&[1]), Filter::default()],
        distinct_values(3, 700),
        vec![authors(&[]), Filter::default()],
    ];
    let ev = with_tags(&[("p", "x")]);
    let mut finished = 0;
    for steps in [1, 7, 50, 300, 6000] {
        for turn in 0..500 {
            let filters = &variants[turn * steps % 7 % variants.len()];
            finished += usize::from(index.insert_some(1, filters, steps).is_some());
            index.check();
            assert!(index.matched(&ev).len() <= 1);
        }
    }
    assert!(finished > 100, "{finished}");
    index.remove(&1);
    index.check_released();
}

#[test]
fn 一回の操作でコピーする量は索引サイズに依存しない() {
    const SUBS: usize = 150_000;
    const MOST: usize = 20_000;
    let shared = kinds(&[1]);
    let filters = |n: usize| match n % 2 {
        0 => distinct_values(n, 1),
        _ => vec![shared.clone()],
    };
    let mut index = SubIndex::new();
    let mut largest = 0;
    for n in 0..SUBS {
        let filters = filters(n);
        largest = largest.max(copies_during(|| {
            index.insert(n, &filters);
        }));
    }
    assert!((1000..MOST).contains(&largest), "{largest}");
    for call in 0..SUBS {
        let n = call * 7919 % SUBS;
        let copied = copies_during(|| {
            index.remove(&n);
        });
        assert!(copied < MOST, "{call}: {copied}");
    }
    index.check_released();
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
fn 別形式のイベント表現でも同じ一致結果になる() {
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
    InsertSome(u8, Vec<Filter>, usize),
    Remove(u8),
    KeepOneIn(u8),
    Tidy(usize),
    Match(Event),
}

fn ops(keys: u8, size: usize, len: usize) -> impl Strategy<Value = Vec<Op>> {
    let filters = move || vec(filter_strategy(size), 0..4);
    let op = prop_oneof![
        30 => (0..keys, filters()).prop_map(|(k, f)| Op::Insert(k, f)),
        30 => (0..keys / 4 + 1, filters(), 0..size * 4)
            .prop_map(|(k, f, steps)| Op::InsertSome(k, f, steps)),
        20 => (0..keys).prop_map(Op::Remove),
        1 => (2..20u8).prop_map(Op::KeepOneIn),
        10 => (0..size * 4).prop_map(Op::Tidy),
        40 => event_strategy(size * 2).prop_map(Op::Match),
    ];
    vec(op, 0..len)
}

const WHOLE_HASH: u32 = !0;
const TWO_BITS_OF_HASH: u32 = 0b11;

struct Compared {
    index: SubIndex<u8>,
    model: BTreeMap<u8, Vec<Filter>>,
    started: BTreeMap<u8, Vec<Filter>>,
    load: Load,
    heaviest_load_while_deferring: Option<Load>,
}

impl Compared {
    fn insert(&mut self, key: u8, filters: Vec<Filter>) -> Result<(), TestCaseError> {
        self.started.remove(&key);
        let inserted = self.index.insert(key, &filters);
        self.on_inserted(key, filters, inserted)
    }

    fn insert_some(
        &mut self,
        key: u8,
        filters: Vec<Filter>,
        steps: usize,
    ) -> Result<(), TestCaseError> {
        let filters = self.started.remove(&key).unwrap_or(filters);
        match self.index.insert_some(key, &filters, steps) {
            Some(inserted) => self.on_inserted(key, filters, inserted),
            None => {
                self.started.insert(key, filters);
                self.check()
            }
        }
    }

    fn on_inserted(
        &mut self,
        key: u8,
        filters: Vec<Filter>,
        inserted: Inserted,
    ) -> Result<(), TestCaseError> {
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
        self.started.remove(&key);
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
        let values = self.load.values + self.index.hidden_values();
        let mut matched = Vec::new();
        let steps = steps_during(|| matched = self.index.matched(event));
        prop_assert_eq!(&matched, &expected);
        prop_assert!(steps <= values, "{} > {}", steps, values);
        prop_assert_eq!(self.index.matched(&PackedRecord::new(event)), expected);
        self.check()
    }

    fn tidy(&mut self, steps: usize) -> Result<(), TestCaseError> {
        if !self.index.tidy(steps) {
            let most = self.load_kept_in_memory().most_when_tidy(self.index.pace);
            let used = self.index.memory_usage();
            prop_assert!(used <= most, "{} > {}", used, most);
        }
        self.check()
    }

    fn load_with_started(&self) -> Load {
        let mut load = self.load;
        (self.started.values()).for_each(|filters| load.add(Load::of(filters)));
        load
    }

    fn load_kept_in_memory(&mut self) -> Load {
        let load = self.load_with_started();
        let is_deferring = self.index.restarted_insertions > 0
            || (self.heaviest_load_while_deferring.is_some() && !self.index.is_tidy);
        self.heaviest_load_while_deferring = is_deferring.then(|| {
            (self.heaviest_load_while_deferring)
                .filter(|heaviest| heaviest.guide() > load.guide())
                .unwrap_or(load)
        });
        self.heaviest_load_while_deferring.unwrap_or(load)
    }

    fn check(&mut self) -> Result<(), TestCaseError> {
        let load = self.load_kept_in_memory();
        let Self { index, model, .. } = self;
        index.check();
        prop_assert_eq!(index.len(), model.len());
        for (key, filters) in &*model {
            prop_assert_eq!(index.values_of(key), Some(count_values(filters)));
        }
        let live = model.values().flatten().filter(|f| !f.is_empty_set());
        prop_assert_eq!(index.filter_count(), live.count());

        let (used, most) = (index.memory_usage(), load.most_in_any_order(index.pace));
        prop_assert!(used <= most, "{} > {}", used, most);
        let (in_use, guide) = (index.memory_of_live_subs(), load.guide() + SMALL_FIXED_COST);
        prop_assert!(in_use <= guide, "{} > {}", in_use, guide);
        Ok(())
    }
}

fn compare_with_brute_force(
    ops: Vec<Op>,
    kept_hash_bits: u32,
    pace: Pace,
) -> Result<(), TestCaseError> {
    let mut compared = Compared {
        index: SubIndex::with_settings(kept_hash_bits, pace),
        model: BTreeMap::new(),
        started: BTreeMap::new(),
        load: Load::default(),
        heaviest_load_while_deferring: None,
    };
    for op in ops {
        match op {
            Op::Insert(key, filters) => compared.insert(key, filters)?,
            Op::InsertSome(key, filters, steps) => compared.insert_some(key, filters, steps)?,
            Op::Remove(key) => compared.remove(key)?,
            Op::KeepOneIn(step) => {
                let keys: Vec<u8> = compared.model.keys().copied().collect();
                for key in keys.into_iter().filter(|key| key % step != 0) {
                    compared.remove(key)?;
                }
            }
            Op::Tidy(steps) => compared.tidy(steps)?,
            Op::Match(event) => compared.find_matches(&event)?,
        }
    }
    let keys: Vec<u8> = (compared.model.keys())
        .chain(compared.started.keys())
        .copied()
        .collect();
    for key in keys {
        compared.remove(key)?;
    }
    prop_assert_eq!(compared.load.values, 0);
    compared.index.check_released();
    Ok(())
}

fn pace() -> impl Strategy<Value = Pace> {
    let usual = Pace::USUAL;
    let free = prop_oneof![Just(0), Just(1024), Just(usual.tolerated_free_bytes)];
    let backlog = prop_oneof![
        Just(0),
        Just(1024),
        Just(usual.tolerated_backlog_bytes),
        Just(Pace::LEFT_TO_CALLER.tolerated_backlog_bytes),
    ];
    let steps = prop_oneof![Just(0), 1..6usize, Just(usual.steps_per_call)];
    (free, backlog, steps).prop_map(|(free, backlog, steps_per_call)| Pace {
        tolerated_free_bytes: free,
        tolerated_backlog_bytes: backlog,
        steps_per_call,
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]

    #[test]
    fn 総当たりと同じ結果になり処理コストもメモリも値総数に見合う(
        ops in ops(12, 5, 60),
        pace in pace(),
    ) {
        compare_with_brute_force(ops, WHOLE_HASH, pace)?;
    }

    #[test]
    fn ハッシュ衝突が頻発しても総当たりと同じ結果になる(
        ops in ops(12, 5, 60),
        pace in pace(),
    ) {
        compare_with_brute_force(ops, TWO_BITS_OF_HASH, pace)?;
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(100))]

    #[test]
    fn 購読と値が多数でも総当たりと同じ結果になる(
        ops in ops(200, 25, 400),
        pace in pace(),
    ) {
        compare_with_brute_force(ops, WHOLE_HASH, pace)?;
    }
}
