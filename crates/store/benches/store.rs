use std::hint::black_box;
use std::ops::ControlFlow;
use std::time::{Duration, Instant};

use criterion::{
    BatchSize, BenchmarkId, Criterion, SamplingMode, Throughput, criterion_group, criterion_main,
};
use sabotenic_proto::{Event, EventView, Filter, TagFilter};
use sabotenic_store::{
    Count, Durability, Progress, Query, ReadRules, Readers, Record, Store, StoreOptions, Viewer,
};
use tempfile::TempDir;

const EVENTS: u64 = 100_000;
const AUTHORS: u64 = 2_000;
const OLDEST: u64 = 1_700_000_000;
const NOW: u64 = OLDEST + EVENTS;
const JSON_LEN: usize = 500;
const EVENTS_PER_REPLY_TO_FIRST: u64 = 1_000;
const EVENTS_PER_REACTION_TO_POPULAR: u64 = 10;
const MAP_SIZE: usize = 1 << 30;
const HEAVY_EVENTS: u64 = 100;
const HEAVY_TAGS: u64 = 1_999;
const HEAVY_JSON_LEN: usize = 25_000;
const WRITE_BUDGET: usize = 4_096;
const QUERY_BUDGET: usize = 512;
const SLICE_BYTES: usize = 64 * 1024;
const WIDE_AUTHORS: u64 = 64;
const WIDE_KINDS: u16 = 64;
const WIDE_FILTERS: usize = 10;
const FOLLOWED_AUTHORS: u64 = 500;
const FOLLOWED_AUTHORS_WITH_EVENTS: u64 = 5;
const SPARSE_AUTHORS_WITH_EVENTS: u64 = 60;
const FIRST_DISCUSSED_NOTE: u64 = 100;
const REPEATS_TO_TIME_SLICES: usize = 50;

fn split_mix(seed: u64) -> u64 {
    let mut x = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn bytes32(domain: u64, n: u64) -> [u8; 32] {
    let mut out = [0; 32];
    let (words, _) = out.as_chunks_mut::<8>();
    for (i, bytes) in words.iter_mut().enumerate() {
        let word = split_mix(split_mix(domain * 4 + i as u64) ^ n);
        *bytes = word.to_be_bytes();
    }
    out
}

fn event_id(n: u64) -> [u8; 32] {
    bytes32(1, n)
}

fn pubkey(n: u64) -> [u8; 32] {
    bytes32(2, n)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn event(n: u64) -> Event {
    let random = split_mix(n ^ 0x5a5a);
    let kind = match random % 100 {
        0..70 => 1,
        70..90 => 7,
        90..97 => 6,
        _ => 30023,
    };
    let reply_to = if n % EVENTS_PER_REPLY_TO_FIRST == 1 {
        0
    } else {
        (random >> 8) % n.max(1)
    };
    let tag = |name: &str, value: String| vec![name.to_string(), value];
    let mut tags = vec![
        tag("e", hex(&event_id(reply_to))),
        tag("p", hex(&pubkey((random >> 16) % AUTHORS))),
    ];
    if kind == 30023 {
        tags.push(tag("d", n.to_string()));
    }
    Event {
        id: event_id(n),
        pubkey: pubkey((random >> 32) % AUTHORS),
        created_at: OLDEST + n,
        kind,
        tags,
        content: String::new(),
        sig: [0; 64],
    }
}

fn tag_filter(name: u8, values: impl IntoIterator<Item = Vec<u8>>) -> Filter {
    let values = values.into_iter().collect();
    Filter {
        tags: vec![TagFilter { name, values }],
        ..Default::default()
    }
}

fn open(durability: Durability) -> (Store, TempDir) {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let options = StoreOptions {
        durability,
        ..StoreOptions::new(MAP_SIZE)
    };
    (Store::open(dir.path(), &options).unwrap(), dir)
}

fn write(store: &Store, events: &[Event], json: &[u8]) {
    write_with(store, events, json, usize::MAX);
}

fn write_with(store: &Store, events: &[Event], json: &[u8], budget: usize) {
    let mut done = 0;
    while done < events.len() {
        let items = events[done..].iter().map(|ev| (ev, json));
        let written = black_box(store.write_batch(items, NOW, budget).unwrap());
        assert!(written.outcomes.iter().all(|outcome| outcome.is_stored()));
        done += written.outcomes.len();
    }
}

fn write_batches(c: &mut Criterion) {
    let json = vec![b'x'; JSON_LEN];
    let mut group = c.benchmark_group("write_batch");
    group
        .sampling_mode(SamplingMode::Flat)
        .sample_size(10)
        .warm_up_time(Duration::from_secs(1))
        .measurement_time(Duration::from_secs(3));
    for durability in [Durability::Full, Durability::DeferMeta, Durability::None] {
        for size in [1u64, 10, 100, 1_000] {
            group.throughput(Throughput::Elements(size));
            let id = BenchmarkId::new(format!("{durability:?}"), size);
            group.bench_function(id, |b| {
                b.iter_custom(|iterations| {
                    let (store, _dir) = open(durability);
                    let events: Vec<Event> = (0..iterations * size).map(event).collect();
                    let start = Instant::now();
                    for batch in events.chunks(size as usize) {
                        write(&store, batch, &json);
                    }
                    start.elapsed()
                });
            });
        }
    }
    group.finish();
}

fn followed_since(first_author: u64, seconds_ago: u64) -> Filter {
    let authors = first_author..first_author + FOLLOWED_AUTHORS;
    Filter {
        authors: Some(authors.map(pubkey).collect()),
        kinds: Some(vec![1, 6]),
        since: Some(NOW - seconds_ago),
        limit: Some(20),
        ..Default::default()
    }
}

fn run(store: &Store, filter: &Filter) -> (usize, usize) {
    let (mut events, mut bytes) = (0, 0);
    store
        .query_all(vec![filter.clone()], NOW, |rec| {
            events += 1;
            bytes += black_box(rec.json()).len();
            ControlFlow::Continue(())
        })
        .unwrap();
    (events, bytes)
}

fn reads(c: &mut Criterion) {
    let (store, _dir) = open(Durability::None);
    let json = vec![b'x'; JSON_LEN];
    let events: Vec<Event> = (0..EVENTS).map(event).collect();
    for batch in events.chunks(1_000) {
        write(&store, batch, &json);
    }
    drop(events);
    println!("{:#?}", store.stats().unwrap());

    let mut group = c.benchmark_group("contains");
    for (name, first) in [("hit", 0), ("miss", EVENTS)] {
        let ids: Vec<_> = (first..first + EVENTS).map(event_id).collect();
        let mut ids = ids.iter().cycle();
        group.bench_function(name, |b| {
            b.iter(|| store.contains(black_box(ids.next().unwrap())).unwrap());
        });
    }
    group.finish();

    let replies = tag_filter(b'e', [hex(&event_id(0)).into_bytes()]);
    let mostly_silent = AUTHORS - FOLLOWED_AUTHORS_WITH_EVENTS;
    let sparse = AUTHORS - SPARSE_AUTHORS_WITH_EVENTS;
    let queries = [
        (
            "author_1_latest_20",
            Filter {
                authors: Some(vec![pubkey(1)]),
                limit: Some(20),
                ..Default::default()
            },
        ),
        (
            "authors_500_kind_1_latest_100",
            Filter {
                authors: Some((0..500).map(pubkey).collect()),
                kinds: Some(vec![1]),
                limit: Some(100),
                ..Default::default()
            },
        ),
        (
            "sparse_authors_500_kind_1_latest_100",
            Filter {
                authors: Some((sparse..sparse + FOLLOWED_AUTHORS).map(pubkey).collect()),
                kinds: Some(vec![1]),
                limit: Some(100),
                ..Default::default()
            },
        ),
        (
            "authors_500_kinds_2_last_2000s_latest_20",
            followed_since(0, 2_000),
        ),
        (
            "silent_authors_500_kinds_2_last_2000s_latest_20",
            followed_since(mostly_silent, 2_000),
        ),
        (
            "silent_authors_500_kinds_2_last_10000s_latest_20",
            followed_since(mostly_silent, 10_000),
        ),
        ("e_tag_1", replies.clone()),
        (
            "kind_7_latest_100",
            Filter {
                kinds: Some(vec![7]),
                limit: Some(100),
                ..Default::default()
            },
        ),
        (
            "latest_100",
            Filter {
                limit: Some(100),
                ..Default::default()
            },
        ),
    ];
    let mut group = c.benchmark_group("query");
    for (name, filter) in &queries {
        println!("{name}: {} 件", run(&store, filter).0);
        group.bench_function(*name, |b| b.iter(|| run(&store, black_box(filter))));
    }
    group.finish();

    let counts = [
        (
            "e_tag_1_kind_7",
            Filter {
                kinds: Some(vec![7]),
                ..replies
            },
        ),
        (
            "kind_1",
            Filter {
                kinds: Some(vec![1]),
                ..Default::default()
            },
        ),
        (
            "authors_500_kind_1",
            Filter {
                authors: Some((0..500).map(pubkey).collect()),
                kinds: Some(vec![1]),
                ..Default::default()
            },
        ),
    ];
    let mut group = c.benchmark_group("count");
    for (name, filter) in &counts {
        group.bench_function(*name, |b| {
            b.iter(|| store.count_all(vec![filter.clone()], NOW).unwrap());
        });
    }
    group.finish();

    all_events(c, &store);
    wide_filters(c, &store);
    sliced_queries(c, &store);
}

fn all_events(c: &mut Criterion, store: &Store) {
    let run = |on_event: &mut dyn FnMut(&Record<'_>)| {
        let mut query = Query::new(vec![Filter::default()], NOW);
        let mut step = || {
            store.query_step(&mut query, QUERY_BUDGET, |rec| {
                on_event(rec);
                ControlFlow::Continue(())
            })
        };
        while step().unwrap() == Progress::More {}
    };
    let mut group = c.benchmark_group("all_events");
    group.throughput(Throughput::Elements(EVENTS));
    group.bench_function("ids_and_times", |b| {
        b.iter(|| {
            let mut items = Vec::with_capacity(EVENTS as usize);
            run(&mut |rec| items.push((rec.created_at(), *rec.id())));
            items
        });
    });
    group.bench_function("json", |b| {
        b.iter(|| {
            let mut json = Vec::with_capacity(EVENTS as usize * JSON_LEN);
            run(&mut |rec| json.extend_from_slice(rec.json()));
            json
        });
    });
    group.bench_function("count", |b| {
        b.iter(|| store.count_all(vec![Filter::default()], NOW).unwrap());
    });
    group.finish();
}

fn next_slice(store: &Store, query: &mut Query, budget: usize, slice_bytes: usize) -> usize {
    let (mut events, mut bytes) = (0, 0);
    let step = store.query_step(query, budget, |rec| {
        events += 1;
        bytes += black_box(rec.json()).len();
        if bytes < slice_bytes {
            ControlFlow::Continue(())
        } else {
            ControlFlow::Break(())
        }
    });
    step.unwrap();
    events
}

#[inline(never)]
fn run_in_slices(store: &Store, filters: &[Filter], budget: usize, slice_bytes: usize) -> usize {
    let mut query = Query::new(filters.to_vec(), NOW);
    let mut events = 0;
    while !query.is_done() {
        events += next_slice(store, &mut query, budget, slice_bytes);
    }
    events
}

fn shortest_time_of_slices(
    store: &Store,
    filters: &[Filter],
    budget: usize,
    slice_bytes: usize,
) -> Vec<Duration> {
    let mut shortest = Vec::new();
    let is_test = std::env::args().any(|arg| arg == "--test");
    let repeats = if is_test { 1 } else { REPEATS_TO_TIME_SLICES };
    for _ in 0..repeats {
        let mut query = Query::new(filters.to_vec(), NOW);
        for slice in 0.. {
            if query.is_done() {
                break;
            }
            let start = Instant::now();
            black_box(next_slice(store, &mut query, budget, slice_bytes));
            let elapsed = start.elapsed();
            match shortest.get_mut(slice) {
                Some(time) => *time = elapsed.min(*time),
                None => shortest.push(elapsed),
            }
        }
    }
    shortest
}

fn sliced_queries(c: &mut Criterion, store: &Store) {
    let sparse = AUTHORS - SPARSE_AUTHORS_WITH_EVENTS;
    let of_authors = |first: u64, authors: u64, kinds: &[u16], limit| Filter {
        authors: Some((first..first + authors).map(pubkey).collect()),
        kinds: Some(kinds.to_vec()),
        limit,
        ..Default::default()
    };
    let reactions_to = |notes: u64| Filter {
        kinds: Some(vec![1, 6, 7]),
        ..tag_filter(
            b'e',
            (FIRST_DISCUSSED_NOTE..FIRST_DISCUSSED_NOTE + notes)
                .map(|n| hex(&event_id(n)).into_bytes()),
        )
    };
    let mentions_of = |people: u64| Filter {
        limit: Some(500),
        ..tag_filter(b'p', (0..people).map(|n| hex(&pubkey(n)).into_bytes()))
    };
    let queries = [
        (
            "authors_100_kind_1_latest_500",
            of_authors(0, 100, &[1], Some(500)),
        ),
        (
            "authors_500_kind_1_latest_500",
            of_authors(0, 500, &[1], Some(500)),
        ),
        (
            "sparse_authors_500_kind_1_latest_100",
            of_authors(sparse, 500, &[1], Some(100)),
        ),
        (
            "sparse_authors_500_kinds_2_latest_20",
            of_authors(sparse, 500, &[1, 6], Some(20)),
        ),
        (
            "authors_500_kind_1_latest_100",
            of_authors(0, 500, &[1], Some(100)),
        ),
        ("authors_500_kind_30023", of_authors(0, 500, &[30023], None)),
        ("e_tags_100_kinds_3", reactions_to(100)),
        ("p_tags_100_latest_500", mentions_of(100)),
        (
            "kind_7_latest_500",
            Filter {
                kinds: Some(vec![7]),
                limit: Some(500),
                ..Default::default()
            },
        ),
    ];
    let wide = ("ten_wide_filters", vec![wide_filter(); WIDE_FILTERS]);
    let queries = queries.map(|(name, filter)| (name, vec![filter]));
    let mut group = c.benchmark_group("sliced");
    for (name, filters) in queries.iter().chain([&wide]) {
        for (limits, budget, slice_bytes) in [
            ("whole", usize::MAX, usize::MAX),
            ("slices", QUERY_BUDGET, SLICE_BYTES),
        ] {
            let events = run_in_slices(store, filters, budget, slice_bytes);
            let times = shortest_time_of_slices(store, filters, budget, slice_bytes);
            println!("{name}/{limits}: {events} 件、スライスごとの時間 {times:?}");
            group.bench_function(BenchmarkId::new(*name, limits), |b| {
                b.iter(|| run_in_slices(store, black_box(filters), budget, slice_bytes));
            });
        }
    }
    group.finish();
}

fn count_reactions_to_popular(c: &mut Criterion) {
    let popular = hex(&event_id(EVENTS));
    let (store, _dir) = open(Durability::None);
    let json = vec![b'x'; JSON_LEN];
    let events: Vec<Event> = (0..EVENTS)
        .map(|n| {
            let mut ev = event(n);
            if n % EVENTS_PER_REACTION_TO_POPULAR == 0 {
                ev.kind = 7;
                ev.tags = vec![vec!["e".to_string(), popular.clone()]];
            }
            ev
        })
        .collect();
    for batch in events.chunks(1_000) {
        write(&store, batch, &json);
    }
    drop(events);

    let about_popular = tag_filter(b'e', [popular.into_bytes()]);
    let reactions = Filter {
        kinds: Some(vec![7]),
        ..about_popular.clone()
    };
    let mut about_two = about_popular.clone();
    about_two.tags[0]
        .values
        .push(hex(&event_id(1)).into_bytes());
    let notes_and_messages = Filter {
        kinds: Some(vec![1, 4]),
        ..Default::default()
    };
    let anyone = Viewer::default();
    let stranger = Viewer::new(ReadRules::new([(4, Readers::AuthorAndTagged)]), &[]);
    let mut group = c.benchmark_group("count");
    for (name, filter, viewer) in [
        ("popular_e_tag_kind_7", reactions, &anyone),
        ("restricted_popular_e_tag", about_popular, &stranger),
        ("restricted_e_tags_2", about_two, &stranger),
        ("restricted_kinds_1_and_4", notes_and_messages, &stranger),
    ] {
        println!("{name}: {} 件", count_for(&store, &filter, viewer));
        group.bench_function(name, |b| b.iter(|| count_for(&store, &filter, viewer)));
    }
    group.finish();
}

#[inline(never)]
fn count_for(store: &Store, filter: &Filter, viewer: &Viewer) -> u64 {
    let mut count = Count::for_viewer(vec![filter.clone()], NOW, viewer.clone());
    store.count_step(&mut count, usize::MAX).unwrap();
    count.total()
}

fn wide_filter() -> Filter {
    Filter {
        authors: Some((0..WIDE_AUTHORS).map(pubkey).collect()),
        kinds: Some((0..WIDE_KINDS).collect()),
        ..Default::default()
    }
}

fn wide_filters(c: &mut Criterion, store: &Store) {
    let filters = vec![wide_filter(); WIDE_FILTERS];
    let step = |query: &mut Query, budget| {
        let step = store.query_step(query, budget, |rec| {
            black_box(rec.json());
            ControlFlow::Continue(())
        });
        step.unwrap()
    };
    let mut group = c.benchmark_group("wide");
    group.bench_function("new", |b| {
        let copy = || filters.clone();
        b.iter_batched(copy, |f| Query::new(f, NOW), BatchSize::LargeInput);
    });
    group.bench_function("first_step", |b| {
        let new = || Query::new(filters.clone(), NOW);
        let first = |mut query| {
            step(&mut query, QUERY_BUDGET);
            query
        };
        b.iter_batched(new, first, BatchSize::LargeInput);
    });
    group.bench_function("all_steps", |b| {
        let new = || Query::new(filters.clone(), NOW);
        let all = |mut query| {
            while step(&mut query, QUERY_BUDGET) == Progress::More {}
            query
        };
        b.iter_batched(new, all, BatchSize::LargeInput);
    });
    group.finish();
}

fn heavy_event(n: u64) -> Event {
    let mut ev = event(n);
    ev.kind = 1;
    ev.pubkey = pubkey(0);
    ev.tags = vec![vec!["a".to_string(), "x".to_string()]];
    ev.tags.extend((0..HEAVY_TAGS).map(|tag| {
        let value = split_mix(n * HEAVY_TAGS + tag);
        vec!["t".to_string(), format!("{value:x}")]
    }));
    ev
}

fn unmatched_filter(salt: u64) -> Filter {
    let values = (0..2_000).map(|n| format!("none-{salt}-{n}").into_bytes());
    tag_filter(b't', values)
}

fn repeat(name: &str, mut has_more_after_step: impl FnMut() -> bool) {
    let mut steps = Vec::new();
    loop {
        let start = Instant::now();
        let has_more = has_more_after_step();
        steps.push(start.elapsed());
        if !has_more {
            break;
        }
    }
    println!(
        "heavy/{name}: {} ステップ、合計 {:?}、最長 {:?}",
        steps.len(),
        steps.iter().sum::<Duration>(),
        steps.iter().max().unwrap()
    );
}

fn heavy_inputs(_: &mut Criterion) {
    let (store, _dir) = open(Durability::Full);
    let json = vec![b'x'; HEAVY_JSON_LEN];
    let events: Vec<Event> = (0..HEAVY_EVENTS).map(heavy_event).collect();
    let mut waiting = events.as_slice();
    repeat("write_batch", || {
        let items = waiting.iter().map(|ev| (ev, json.as_slice()));
        let written = store.write_batch(items, NOW, WRITE_BUDGET).unwrap();
        waiting = &waiting[written.outcomes.len()..];
        !waiting.is_empty()
    });

    let shared_tag = tag_filter(b'a', [b"x".to_vec()]);
    let mut both_tags = shared_tag.clone();
    both_tags.tags.extend(unmatched_filter(0).tags);
    let mut ten_filters: Vec<Filter> = (0..9).map(unmatched_filter).collect();
    ten_filters.push(shared_tag);
    for (name, filters) in [
        ("query/both_tags", vec![both_tags]),
        ("query/ten_filters", ten_filters),
    ] {
        let mut query = Query::new(filters, NOW);
        repeat(name, || {
            let step = store.query_step(&mut query, QUERY_BUDGET, |rec| {
                black_box(rec.json());
                ControlFlow::Continue(())
            });
            step.unwrap() == Progress::More
        });
    }

    let request = Event {
        kind: 5,
        tags: events
            .iter()
            .map(|ev| vec!["e".to_string(), hex(&ev.id)])
            .collect(),
        ..heavy_event(HEAVY_EVENTS)
    };
    repeat("deletion_request", || {
        let items = [(&request, json.as_slice())];
        let _ = black_box(store.write_batch(items, NOW, WRITE_BUDGET).unwrap());
        false
    });
    repeat("clean_up", || {
        store.clean_up(NOW, WRITE_BUDGET).unwrap().has_backlog
    });
}

criterion_group!(
    benches,
    write_batches,
    reads,
    count_reactions_to_popular,
    heavy_inputs
);
criterion_main!(benches);
