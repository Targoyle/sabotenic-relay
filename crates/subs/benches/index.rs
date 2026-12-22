mod common;

use std::{
    hint::black_box,
    time::{Duration, Instant},
};

use common::*;
use criterion::{BatchSize, BenchmarkId, Criterion, criterion_group, criterion_main};
use sabotenic_proto::{Event, Filter};
use sabotenic_subs::SubIndex;

type Key = (u32, u32);

fn build(filters: &[Filter]) -> SubIndex<Key> {
    let mut index = SubIndex::new();
    for (n, filter) in (0..).zip(filters) {
        index.insert((n, 0), std::slice::from_ref(filter));
    }
    index
}

fn matched(index: &mut SubIndex<Key>, ev: &Event) -> usize {
    let mut out = Vec::new();
    index.find_matches(ev, &mut out);
    out.len()
}

fn note_with_matches(index: &mut SubIndex<Key>, wanted: usize) -> Event {
    let mut rank = 1;
    let mut best = event(author(rank), 1, &[]);
    let mut best_diff = usize::MAX;
    while rank < AUTHORS {
        let ev = event(author(rank), 1, &[("t", bytes32(5, 1))]);
        let diff = matched(index, &ev).abs_diff(wanted);
        if diff < best_diff {
            (best, best_diff) = (ev, diff);
        }
        rank += 1 + rank / 20;
    }
    best
}

fn matching(c: &mut Criterion) {
    for n in [10_000, 100_000] {
        let filters = population(n);
        let mut index = build(&filters);
        eprintln!(
            "購読 {n}: 著者の延べ数 {}、索引のメモリの見積もり {:.1} MB",
            (filters.iter())
                .flat_map(|f| &f.authors)
                .map(Vec::len)
                .sum::<usize>(),
            index.memory_usage() as f64 / 1e6,
        );

        let stranger = bytes32(9, 1);
        let mut cases = vec![
            (
                "none",
                event(
                    stranger,
                    1111,
                    &[("e", bytes32(9, 2)), ("p", bytes32(9, 3))],
                ),
            ),
            (
                "few",
                event(
                    stranger,
                    7,
                    &[("e", bytes32(2, 300)), ("p", author(12_345))],
                ),
            ),
            ("popular_other_kind", event(author(1), 7, &[])),
            ("popular_note", event(author(1), 1, &[])),
        ];
        let note = note_with_matches(&mut index, 300);
        cases.push(("hundreds", note));
        let follows: Vec<_> = (1..=2000).map(|k| ("p", author(k * 40))).collect();
        cases.push(("contact_list_2000", event(stranger, 3, &follows)));

        let mut group = c.benchmark_group(format!("match/{n}"));
        let mut out = Vec::new();
        for (name, ev) in &cases {
            eprintln!("  {name}: 一致 {} 件", matched(&mut index, ev));
            group.bench_function(*name, |b| {
                b.iter(|| {
                    out.clear();
                    index.find_matches(black_box(ev), &mut out);
                    black_box(out.len())
                })
            });
        }

        for k in 0..3 {
            index.insert((k, 1), &[Filter::default()]);
        }
        let mut rng = Rng::new(11);
        let stream: Vec<Event> = (0..4096).map(|_| incoming(&mut rng)).collect();
        let total: usize = stream.iter().map(|ev| matched(&mut index, ev)).sum();
        eprintln!(
            "  stream: 一致は平均 {:.0} 件",
            total as f64 / stream.len() as f64
        );
        let mut next = stream.iter().cycle();
        group.bench_function("stream", |b| {
            b.iter(|| {
                out.clear();
                index.find_matches(black_box(next.next().unwrap()), &mut out);
                black_box(out.len())
            })
        });
        group.finish();

        let mut group = c.benchmark_group(format!("brute_force/{n}"));
        group.sample_size(10);
        for (name, ev) in &cases[..2] {
            group.bench_function(*name, |b| {
                b.iter(|| {
                    out.clear();
                    let hits = (0..)
                        .zip(&filters)
                        .filter(|(_, f)| f.matches(black_box(ev)));
                    out.extend(hits.map(|(k, _)| (k, 0)));
                    black_box(out.len())
                })
            });
        }
        group.finish();
    }
}

fn heavy_inputs(c: &mut Criterion) {
    const FILTERS: usize = 320;
    const VALUES: u64 = 2000;
    let me = bytes32(9, 1);
    let mut group = c.benchmark_group("heavy/320x2000");
    let mut out = Vec::new();

    let mut index = build(&vec![
        Filter {
            tags: vec![numbered_tag(0..VALUES)],
            since: Some(u64::MAX),
            ..Default::default()
        };
        FILTERS
    ]);
    let ev = numbered_event(me, 0..VALUES);
    group.bench_function("all_values_posted", |b| {
        b.iter(|| {
            index.find_matches(black_box(&ev), &mut out);
            assert!(out.is_empty());
        })
    });

    let even = (0..VALUES).map(|n| n * 2);
    let odd = (0..VALUES).map(|n| n * 2 + 1);
    let mut filters = vec![Filter {
        tags: vec![numbered_tag(0..VALUES * 2)],
        since: Some(u64::MAX),
        ..Default::default()
    }];
    filters.resize(
        FILTERS + 1,
        Filter {
            authors: Some(vec![me]),
            tags: vec![numbered_tag(even)],
            ..Default::default()
        },
    );
    let mut index = build(&filters);
    let ev = numbered_event(me, odd);
    group.bench_function("rest_without_overlap", |b| {
        b.iter(|| {
            index.find_matches(black_box(&ev), &mut out);
            assert!(out.is_empty());
        })
    });
    group.finish();
}

fn updating(c: &mut Criterion) {
    let mut index = build(&population(100_000));
    let mut rng = Rng::new(13);
    let mut cases: Vec<(String, Vec<Filter>)> = vec![
        ("p_1".into(), (0..64).map(|_| mentions(&mut rng)).collect()),
        ("ids".into(), (0..64).map(|_| by_ids(&mut rng)).collect()),
    ];
    for len in [10, 100, 1000] {
        cases.push((
            format!("authors_{len}"),
            (0..64).map(|_| feed(&mut rng, len)).collect(),
        ));
    }
    let key = |k: usize| (k as u32, 2);

    let mut group = c.benchmark_group("update/100000");
    for (name, filters) in &cases {
        let mut timed = |measure_insert: bool, iters: u64| {
            let mut total = Duration::ZERO;
            let mut left = iters as usize;
            while left > 0 {
                let batch = &filters[..left.min(filters.len())];
                let start = Instant::now();
                for (k, filter) in batch.iter().enumerate() {
                    index.insert(key(k), std::slice::from_ref(filter));
                }
                let inserted = start.elapsed();
                let start = Instant::now();
                for k in 0..batch.len() {
                    index.remove(&key(k));
                }
                total += if measure_insert {
                    inserted
                } else {
                    start.elapsed()
                };
                left -= batch.len();
            }
            total
        };
        group.bench_function(BenchmarkId::new("insert", name), |b| {
            b.iter_custom(|iters| timed(true, iters))
        });
        group.bench_function(BenchmarkId::new("remove", name), |b| {
            b.iter_custom(|iters| timed(false, iters))
        });
    }

    let before = feed(&mut rng, 1000);
    let mut after = before.clone();
    after.authors.as_mut().unwrap().push(bytes32(9, 9));
    let pair = [before, after];
    let mut turn = 0;
    index.insert(key(0), &pair[..1]);
    group.bench_function("replace/authors_1000", |b| {
        b.iter_batched(
            || {
                turn ^= 1;
                turn
            },
            |turn| index.insert(key(0), std::slice::from_ref(&pair[turn])),
            BatchSize::SmallInput,
        )
    });
    group.finish();
}

criterion_group!(benches, matching, heavy_inputs, updating);
criterion_main!(benches);
