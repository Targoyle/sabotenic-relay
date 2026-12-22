use std::hint::black_box;
use std::ops::ControlFlow;
use std::time::{Duration, Instant};

use criterion::{
    BenchmarkId, Criterion, SamplingMode, Throughput, criterion_group, criterion_main,
};
use sabotenic_proto::{Event, Filter, TagFilter};
use sabotenic_store::{Durability, Store, StoreOptions};
use tempfile::TempDir;

const EVENTS: u64 = 100_000;
const AUTHORS: u64 = 2_000;
const OLDEST: u64 = 1_700_000_000;
const NOW: u64 = OLDEST + EVENTS;
const JSON_LEN: usize = 500;
const EVENTS_PER_REPLY_TO_FIRST: u64 = 1_000;
const MAP_SIZE: usize = 1 << 30;

fn split_mix(seed: u64) -> u64 {
    let mut x = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn bytes32(domain: u64, n: u64) -> [u8; 32] {
    let mut out = [0; 32];
    for (i, chunk) in out.chunks_exact_mut(8).enumerate() {
        let word = split_mix(split_mix(domain * 4 + i as u64) ^ n);
        chunk.copy_from_slice(&word.to_be_bytes());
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

fn open(durability: Durability) -> (Store, TempDir) {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let options = StoreOptions {
        durability,
        ..StoreOptions::new(MAP_SIZE)
    };
    (Store::open(dir.path(), &options).unwrap(), dir)
}

fn write(store: &Store, events: &[Event], json: &[u8]) {
    let items = events.iter().map(|ev| (ev, json));
    black_box(store.write_batch(items, NOW).unwrap());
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

    let first_event = TagFilter {
        name: b'e',
        values: vec![hex(&event_id(0)).into_bytes()],
    };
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
            "e_tag_1",
            Filter {
                tags: vec![first_event.clone()],
                ..Default::default()
            },
        ),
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
                tags: vec![first_event],
                ..Default::default()
            },
        ),
        (
            "kind_1",
            Filter {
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
}

criterion_group!(benches, write_batches, reads);
criterion_main!(benches);
