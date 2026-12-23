mod common;

use std::{
    hint::black_box,
    time::{Duration, Instant},
};

use common::*;
use sabotenic_search::{
    Limits, MemoryIndex, Merger, NormalizedText, Query, Search, Segment, Source,
};

const PARTS: u64 = 10;
const LIMITS: Limits = Limits {
    steps: 20_000,
    candidates: usize::MAX,
};
const MERGE_STEPS: usize = 1000;

fn per_doc(bytes: usize, docs: u64) -> f64 {
    bytes as f64 / docs as f64
}

fn megabytes(bytes: usize) -> f64 {
    bytes as f64 / 1e6
}

struct Added {
    index: MemoryIndex,
    normalizing: Duration,
    adding: Duration,
    longest: Duration,
}

fn add_all(corpus: &Corpus, docs: std::ops::Range<u64>) -> Added {
    let mut added = Added {
        index: MemoryIndex::new(),
        normalizing: Duration::ZERO,
        adding: Duration::ZERO,
        longest: Duration::ZERO,
    };
    let ids: Vec<u64> = docs.collect();
    for batch in ids.chunks(1000) {
        let raw: Vec<String> = batch.iter().map(|n| corpus.post(*n)).collect();
        let started = Instant::now();
        let texts: Vec<NormalizedText> = raw.iter().map(|text| NormalizedText::new(text)).collect();
        added.normalizing += started.elapsed();
        for (n, text) in batch.iter().zip(&texts) {
            let started = Instant::now();
            added
                .index
                .add(id_of(*n), text)
                .expect("ID 順に追加している");
            let took = started.elapsed();
            added.adding += took;
            added.longest = added.longest.max(took);
        }
    }
    added
}

fn report_memory(corpus: &Corpus) {
    println!(
        "{:>8} {:>10} {:>10} {:>10} {:>12} {:>12} {:>10} {:>10} {:>10} {:>10}",
        "memory",
        "MB",
        "B/doc",
        "add/s",
        "normalize/s",
        "longest add",
        "segment",
        "MB",
        "B/doc",
        "grams"
    );
    for docs in [10_000, 25_000, 50_000, 100_000] {
        let added = add_all(corpus, 0..docs);
        let started = Instant::now();
        let bytes = added.index.to_segment();
        let building = started.elapsed();
        let used = added.index.memory_usage();
        println!(
            "{docs:>8} {:>10.1} {:>10.1} {:>10.0} {:>12.0} {:>12.1?} {:>10.1?} {:>10.1} {:>10.1} {:>10}",
            megabytes(used),
            per_doc(used, docs),
            docs as f64 / added.adding.as_secs_f64(),
            docs as f64 / added.normalizing.as_secs_f64(),
            added.longest,
            building,
            megabytes(bytes.len()),
            per_doc(bytes.len(), docs),
            Segment::open(&bytes)
                .expect("生成直後のセグメント")
                .gram_count(),
        );
    }
}

fn random_text(first: char, last: char, bytes: usize) -> String {
    let mut rng = Rng::new(SEED);
    let span = last as usize - first as usize + 1;
    let mut text = String::new();
    while text.len() < bytes {
        text.extend(char::from_u32(first as u32 + rng.below(span) as u32));
    }
    text
}

fn posts_joined(corpus: &Corpus, bytes: usize) -> String {
    let mut text = String::new();
    let mut post = 0;
    while text.len() < bytes {
        text.push_str(&corpus.post(post));
        text.push('\n');
        post += 1;
    }
    text
}

fn report_long_texts(corpus: &Corpus) {
    println!(
        "\n{:<10} {:>10} {:>8} {:>12} {:>12} {:>12} {:>12}",
        "long text", "bytes", "grams", "memory", "segment", "segment/text", "fastest add"
    );
    for bytes in [2_000, 8_000, 32_000, 125_000] {
        for (name, text) in [
            ("posts", posts_joined(corpus, bytes)),
            ("kanji", random_text('一', '鿿', bytes)),
            ("hangul", random_text('가', '힣', bytes)),
            ("latin", random_text('à', 'ɏ', bytes)),
        ] {
            let text = NormalizedText::new(&text);
            let (mut index, mut fastest) = (MemoryIndex::new(), Duration::MAX);
            for _ in 0..10 {
                index = MemoryIndex::new();
                let started = Instant::now();
                index.add(1, &text).expect("空のインデックスに追加している");
                fastest = fastest.min(started.elapsed());
            }
            let segment = index.to_segment();
            println!(
                "{name:<10} {:>10} {:>8} {:>12} {:>12} {:>12.2} {fastest:>12.1?}",
                text.as_str().len(),
                Segment::open(&segment)
                    .expect("生成直後のセグメント")
                    .gram_count(),
                index.memory_usage(),
                segment.len(),
                segment.len() as f64 / text.as_str().len() as f64,
            );
        }
    }
}

fn report_merge(parts: &[Vec<u8>], docs: u64) -> Vec<u8> {
    let opened: Vec<Segment<'_>> = (parts.iter())
        .map(|bytes| Segment::open(bytes).expect("生成直後のセグメント"))
        .collect();
    let input: usize = parts.iter().map(Vec::len).sum();
    let mut result = Vec::new();
    for (name, dropped_every) in [("keep all", None), ("drop 10%", Some(10))] {
        let mut merger = Merger::new(&opened).expect("ID 範囲が重複していない");
        let (mut merged, mut out) = (Vec::new(), Vec::new());
        let (mut total, mut longest, mut most_out) = (Duration::ZERO, Duration::ZERO, 0);
        let mut remains = true;
        while remains {
            let started = Instant::now();
            let is_kept = |id: u64| dropped_every.is_none_or(|n| !(id / 3).is_multiple_of(n));
            remains = (merger.advance(MERGE_STEPS, is_kept, &mut out))
                .expect("セグメントが破損していない");
            let took = started.elapsed();
            total += took;
            longest = longest.max(took);
            most_out = most_out.max(out.len());
            merged.append(&mut out);
        }
        println!(
            "merge {name}: {} segments {:.1} MB -> {:.1} MB ({:.1} B/doc of the input), {total:.1?}, {:.0} docs/s, longest advance({MERGE_STEPS}) {longest:.1?}, most output of one call {:.1} KB",
            parts.len(),
            megabytes(input),
            megabytes(merged.len()),
            per_doc(merged.len(), docs),
            docs as f64 / total.as_secs_f64(),
            most_out as f64 / 1e3,
        );
        if dropped_every.is_none() {
            let kept = Segment::open(&merged).expect("生成直後のセグメント").len();
            assert_eq!(kept as u64, docs);
            result = merged;
        }
    }
    result
}

fn report_wrong_candidates(corpus: &Corpus, merged: &[u8]) {
    println!(
        "\n{:<16} {:>10} {:>8} {:>8} {:>7} {:>12} {:>14}",
        "query", "candidates", "wrong", "wrong %", "calls", "all of them", "longest call"
    );
    let segment = Segment::open(merged).expect("生成直後のセグメント");
    let text_of = |id: u64| NormalizedText::new(&corpus.post((id - 1) / 3));
    let more = [
        ("ja_3", "東京都"),
        ("ja_5", "人工知能を"),
        ("en_9", "lightning"),
        ("en_5", "relay"),
    ];
    for (name, search) in QUERIES.iter().chain(&more) {
        let query = Query::parse(search);
        let mut fastest: Vec<Duration> = Vec::new();
        let mut found = Vec::new();
        for _ in 0..5 {
            found.clear();
            let mut state = Search::new(&query);
            let mut remains = true;
            for call in 0.. {
                if !remains {
                    break;
                }
                let started = Instant::now();
                remains = (state.advance(&[Source::Segment(segment)], LIMITS, &mut found))
                    .expect("セグメントが破損していない");
                let took = started.elapsed();
                match fastest.get_mut(call) {
                    Some(fastest) => *fastest = took.min(*fastest),
                    None => fastest.push(took),
                }
            }
            black_box(&found);
        }
        let checked = &found[..found.len().min(20_000)];
        let wrong = checked
            .iter()
            .filter(|id| !query.matches(&text_of(**id)))
            .count();
        println!(
            "{name:<16} {:>10} {wrong:>8} {:>8.2} {:>7} {:>12.1?} {:>14.1?}",
            found.len(),
            wrong as f64 * 100.0 / checked.len().max(1) as f64,
            fastest.len(),
            fastest.iter().sum::<Duration>(),
            fastest.iter().max().unwrap_or(&Duration::ZERO),
        );
    }
}

fn main() {
    let corpus = Corpus::new(SEED);
    report_memory(&corpus);
    report_long_texts(&corpus);
    for docs in wanted_docs() {
        println!("\n{docs} documents");
        let part = docs / PARTS;
        let parts: Vec<Vec<u8>> = (0..PARTS)
            .map(|n| memory_of(&corpus, n * part..(n + 1) * part).to_segment())
            .collect();
        let merged = report_merge(&parts, docs);
        drop(parts);
        let segment = Segment::open(&merged).expect("生成直後のセグメント");
        let started = Instant::now();
        black_box(Segment::open(black_box(&merged)).is_ok());
        let opening = started.elapsed();
        let started = Instant::now();
        segment.verify().expect("セグメントが破損していない");
        println!(
            "one segment: {:.1} MB, {:.1} B/doc, {} grams, open {opening:.1?}, verify {:.1?}",
            megabytes(merged.len()),
            per_doc(merged.len(), docs),
            segment.gram_count(),
            started.elapsed()
        );
        report_wrong_candidates(&corpus, &merged);
    }
}
