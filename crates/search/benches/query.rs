mod common;

use std::hint::black_box;

use common::*;
use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use sabotenic_search::{Limits, NormalizedText, Query, Search, Segment, Source};

const WANTED: usize = 100;
const STEPS: usize = 20_000;

fn first_candidates(query: &Query, sources: &[Source<'_>], found: &mut Vec<u64>) {
    found.clear();
    let mut search = Search::new(query);
    loop {
        let limits = Limits {
            steps: STEPS,
            candidates: WANTED - found.len(),
        };
        let remains = search
            .advance(sources, limits, found)
            .expect("セグメントが破損していない");
        if !remains || found.len() == WANTED {
            return;
        }
    }
}

fn queries(c: &mut Criterion) {
    let corpus = Corpus::new(SEED);
    for docs in wanted_docs() {
        let part = docs / 10;
        let last = memory_of(&corpus, docs - part..docs);
        let mut parts: Vec<Vec<u8>> = (0..9)
            .map(|n| memory_of(&corpus, n * part..(n + 1) * part).to_segment())
            .collect();
        let split: Vec<Source<'_>> = (parts.iter())
            .map(|bytes| Source::Segment(Segment::open(bytes).expect("生成直後のセグメント")))
            .chain([Source::Memory(&last)])
            .collect();
        let mut found = Vec::new();
        let mut group = c.benchmark_group(format!("first_{WANTED}/{docs}/split"));
        for (name, search) in QUERIES {
            let query = Query::parse(search);
            group.bench_function(BenchmarkId::from_parameter(name), |b| {
                b.iter(|| first_candidates(black_box(&query), &split, &mut found));
            });
        }
        group.finish();
        drop(split);

        parts.push(last.to_segment());
        let merged = merge_all(&parts, usize::MAX);
        let whole = [Source::Segment(
            Segment::open(&merged).expect("生成直後のセグメント"),
        )];
        let mut group = c.benchmark_group(format!("first_{WANTED}/{docs}/one_segment"));
        for (name, search) in QUERIES {
            let query = Query::parse(search);
            group.bench_function(BenchmarkId::from_parameter(name), |b| {
                b.iter(|| first_candidates(black_box(&query), &whole, &mut found));
            });
        }
        group.finish();
    }
}

fn texts(c: &mut Criterion) {
    let corpus = Corpus::new(SEED);
    let raw: Vec<String> = (0..1000).map(|n| corpus.post(n)).collect();
    let normalized: Vec<NormalizedText> =
        raw.iter().map(|text| NormalizedText::new(text)).collect();
    let mut group = c.benchmark_group("per_1000_posts");
    let mut text = NormalizedText::default();
    group.bench_function("normalize", |b| {
        b.iter(|| {
            for raw in &raw {
                text.set(black_box(raw));
            }
        });
    });
    for search in ["東京", "機械学習 rust"] {
        let query = Query::parse(search);
        group.bench_function(format!("matches/{search}"), |b| {
            b.iter(|| {
                let matched = normalized.iter().filter(|text| query.matches(text));
                black_box(matched.count())
            });
        });
    }
    group.finish();
}

criterion_group!(benches, queries, texts);
criterion_main!(benches);
