use std::collections::BTreeMap;

use proptest::{collection::vec, option, prelude::*};
use sabotenic_proto::{Event, Filter, TagFilter};

use super::*;
use crate::cost::steps_during;

impl<K: Copy + Eq + Hash> SubIndex<K> {
    fn check(&self) {
        let mut posted = Vec::new();
        let mut held = Vec::new();
        let count = |counts: &mut Vec<usize>, term: u32| {
            let term = term as usize;
            counts.resize(counts.len().max(term + 1), 0);
            counts[term] += 1;
        };
        let mut chained = 0;
        for (sub_id, sub) in self.subs.iter() {
            assert_eq!(
                self.find(self.hashing.hash_one(&sub.key), &sub.key),
                Some(sub_id)
            );
            assert_eq!(self.values_of(&sub.key), Some(sub.values));
            let mut id = sub.first_filter;
            while id != NIL {
                let filter = &self.filters[id];
                assert_eq!(filter.sub, sub_id);
                chained += 1;
                id = filter.next_in_sub;
            }
        }
        let mut heap = 0;
        for (id, filter) in self.filters.iter() {
            heap += filter.heap_bytes();
            for (place, slot) in filter.places.as_slice().iter().zip(0..) {
                let posting = self.terms.postings(place.term).get(place.pos).unwrap();
                assert_eq!((posting.owner.filter, posting.owner.slot), (id, slot));
                count(&mut posted, place.term);
            }
            filter.rest_ids().for_each(|&term| count(&mut held, term));
        }
        assert_eq!(self.by_key.len(), self.subs.len());
        assert_eq!(chained, self.filters.len());
        assert!(self.last_seen_by_filter.len() >= self.filters.len());
        assert_eq!(self.heap_outside_slab, heap);
        self.terms.check(&posted, &held);
    }

    fn check_released(&self) {
        self.check();
        assert_eq!(
            (self.len(), self.filter_count(), self.terms.len()),
            (0, 0, 0)
        );
        assert_eq!(self.memory_usage(), size_of::<Self>());
    }

    fn shorten_hashes_to(&mut self, kept_bits: u32) {
        assert!(self.is_empty());
        self.hashing.kept_bits = kept_bits;
        self.terms.hashing.kept_bits = kept_bits;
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
    assert_eq!(index.terms.len(), 0);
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
    assert_eq!(index.terms.len(), 3);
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

#[test]
fn 登録だけならメモリは_readme_の目安に収まる() {
    let distinct = |n: usize| -> Vec<Filter> {
        vec![Filter {
            tags: vec![numbered(n * 500..(n + 1) * 500)],
            ..Default::default()
        }]
    };
    let in_pairs = |n: usize| distinct(n / 2);
    let only_checked = |n: usize| -> Vec<Filter> {
        vec![Filter {
            tags: distinct(n).remove(0).tags,
            ..authors(&[2])
        }]
    };
    let one_per_condition = |n: usize, digits: usize| -> Vec<Filter> {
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
    };
    let short_values = |n: usize| one_per_condition(n, 37);
    let long_values = |n: usize| one_per_condition(n, 200);
    let shapes: [&dyn Fn(usize) -> Vec<Filter>; 5] = [
        &distinct,
        &in_pairs,
        &only_checked,
        &short_values,
        &long_values,
    ];
    for (shape, filters_for) in shapes.into_iter().enumerate() {
        let mut index = SubIndex::new();
        let (mut values, mut filters, mut long) = (0, 0, 0);
        for n in 0..300usize {
            let given = filters_for(n);
            values += index.insert((n, 0usize), &given).values;
            filters += given.len();
            long += (given.iter().flat_map(|f| &f.tags).flat_map(|t| &t.values))
                .filter(|value| value.len() > 37)
                .map(|value| value.len() + 16)
                .sum::<usize>();
            let guide = 160 * values + 256 * filters + 128 * index.len() + long + 1024;
            let used = index.memory_usage();
            assert!(used <= guide, "{shape} {n}: {used} > {guide}");
        }
        index.check();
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
    Match(Event),
}

fn ops(keys: u8, size: usize, len: usize) -> impl Strategy<Value = Vec<Op>> {
    let op = prop_oneof![
        4 => (0..keys, vec(filter_strategy(size), 0..4)).prop_map(|(k, f)| Op::Insert(k, f)),
        2 => (0..keys).prop_map(Op::Remove),
        4 => event_strategy(size * 2).prop_map(Op::Match),
    ];
    vec(op, 0..len)
}

const WHOLE_HASH: u32 = !0;
const TWO_BITS_OF_HASH: u32 = 0b11;

fn compare_with_brute_force(ops: Vec<Op>, kept_hash_bits: u32) -> Result<(), TestCaseError> {
    let mut index = SubIndex::new();
    index.shorten_hashes_to(kept_hash_bits);
    let mut model: BTreeMap<u8, Vec<Filter>> = BTreeMap::new();
    let mut total_values = 0;
    for op in ops {
        match op {
            Op::Insert(key, filters) => {
                let inserted = index.insert(key, &filters);
                total_values -= inserted.replaced_values.unwrap_or(0);
                total_values += inserted.values;
                prop_assert_eq!(inserted.values, count_values(&filters));
                let replaced = model.insert(key, filters);
                prop_assert_eq!(
                    inserted.replaced_values,
                    replaced.as_deref().map(count_values)
                );
            }
            Op::Remove(key) => {
                let removed = index.remove(&key);
                total_values -= removed.unwrap_or(0);
                prop_assert_eq!(removed, model.remove(&key).as_deref().map(count_values));
            }
            Op::Match(event) => {
                let expected: Vec<u8> = model
                    .iter()
                    .filter(|(_, filters)| filters.iter().any(|f| f.matches(&event)))
                    .map(|(key, _)| *key)
                    .collect();
                let mut matched = Vec::new();
                let steps = steps_during(|| matched = index.matched(&event));
                prop_assert_eq!(&matched, &expected);
                prop_assert!(steps <= total_values, "{} > {}", steps, total_values);
                prop_assert_eq!(index.matched(&PackedRecord::new(&event)), expected);
            }
        }
        index.check();
        prop_assert_eq!(index.len(), model.len());
        prop_assert_eq!(
            total_values,
            model.values().map(|f| count_values(f)).sum::<usize>()
        );
        let live = model.values().flatten().filter(|f| !f.is_empty_set());
        prop_assert_eq!(index.filter_count(), live.count());
    }
    for key in model.keys() {
        total_values -= index.remove(key).unwrap_or(0);
    }
    prop_assert_eq!(total_values, 0);
    index.check_released();
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]

    #[test]
    fn 総当たりと同じ答えになり_手間は値の総数を超えない(ops in ops(12, 5, 60)) {
        compare_with_brute_force(ops, WHOLE_HASH)?;
    }

    #[test]
    fn ハッシュ値が何度も一致しても総当たりと同じ答えになる(ops in ops(12, 5, 60)) {
        compare_with_brute_force(ops, TWO_BITS_OF_HASH)?;
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(100))]

    #[test]
    fn 購読と値が多くても総当たりと同じ答えになる(ops in ops(200, 25, 400)) {
        compare_with_brute_force(ops, WHOLE_HASH)?;
    }
}
