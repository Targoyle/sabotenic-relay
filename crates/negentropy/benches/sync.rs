use std::{hint::black_box, time::Instant};

use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use sabotenic_negentropy::{Client, FrameLimit, Id, ItemSet, ItemSetBuilder, Server};
use sha2::{Digest, Sha256};

type Item = (u64, Id);

const ITEMS: usize = 1_000_000;
const FRAME_BYTES: usize = 64 * 1024;
const FIRST_SECOND: u64 = 1_700_000_000;
const ITEMS_PER_SECOND: u64 = 2;

struct Scattered(u64);

impl Scattered {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mixed = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        let mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        mixed ^ (mixed >> 31)
    }

    fn id(&mut self) -> Id {
        let mut id = [0; 32];
        for bytes in id.as_chunks_mut::<8>().0 {
            *bytes = self.next().to_le_bytes();
        }
        id
    }
}

fn oldest_first(count: usize) -> Vec<Item> {
    let mut scattered = Scattered(1);
    (0..count as u64)
        .map(|n| (FIRST_SECOND + n / ITEMS_PER_SECOND, scattered.id()))
        .collect()
}

fn shuffled(mut items: Vec<Item>) -> Vec<Item> {
    let mut scattered = Scattered(2);
    for last in (1..items.len()).rev() {
        let other = scattered.next() as usize % (last + 1);
        items.swap(last, other);
    }
    items
}

fn set_of(items: &[Item]) -> ItemSet {
    let mut builder = ItemSetBuilder::new(items.len());
    for (created_at, id) in items {
        builder.add(*created_at, *id).unwrap();
    }
    builder.build()
}

fn build(c: &mut Criterion) {
    let items = oldest_first(ITEMS);
    let newest_first: Vec<Item> = items.iter().rev().copied().collect();
    let any_order = shuffled(items);
    let set = set_of(&any_order);
    println!(
        "集合のメモリ: {} バイト（1 件あたり {:.2} バイト）",
        set.memory_usage(),
        set.memory_usage() as f64 / set.len() as f64
    );
    let mut group = c.benchmark_group("build_1m");
    group.sample_size(10);
    for (name, items) in [("newest_first", &newest_first), ("any_order", &any_order)] {
        group.bench_function(name, |b| {
            b.iter_batched(|| (), |()| set_of(items), BatchSize::PerIteration);
        });
        let records: Vec<(u32, Id)> = (items.iter())
            .map(|(created_at, id)| (*created_at as u32, *id))
            .collect();
        group.bench_function(format!("{name}/only_sort_unstable"), |b| {
            b.iter_batched_ref(
                || records.clone(),
                |records| records.sort_unstable(),
                BatchSize::PerIteration,
            );
        });
    }
    group.finish();
}

struct Pair {
    client: ItemSet,
    server: ItemSet,
}

fn pair_with_differences(one_in: u64) -> Pair {
    let items = oldest_first(ITEMS);
    let mut scattered = Scattered(3);
    let draws: Vec<u64> = items.iter().map(|_| scattered.next() % one_in).collect();
    let without = |missing: u64| -> Vec<Item> {
        (items.iter().zip(&draws))
            .filter(|(_, draw)| **draw != missing)
            .map(|(item, _)| *item)
            .collect()
    };
    Pair {
        client: set_of(&without(0)),
        server: set_of(&without(1)),
    }
}

struct Exchange {
    message: Vec<u8>,
    response: Vec<u8>,
}

impl Exchange {
    fn bytes(&self) -> usize {
        self.message.len() + self.response.len()
    }
}

fn limit() -> FrameLimit {
    FrameLimit::new(FRAME_BYTES).unwrap()
}

fn whole_session(name: &str, pair: &Pair) -> Vec<Exchange> {
    let client = Client::new(&pair.client, limit());
    let server = Server::new(&pair.server, limit());
    let mut exchanges = Vec::new();
    let (mut have, mut need) = (0, 0);
    let started = Instant::now();
    let mut next = Some(client.initiate());
    while let Some(message) = next {
        let response = server.respond(&message).unwrap();
        let found = client.reconcile(&response).unwrap();
        have += found.have.len();
        need += found.need.len();
        exchanges.push(Exchange { message, response });
        next = found.next_message;
    }
    println!(
        "{name}: 往復 {} 回、{} バイト、have {have} 件、need {need} 件、{:.1} ms",
        exchanges.len(),
        exchanges.iter().map(Exchange::bytes).sum::<usize>(),
        started.elapsed().as_secs_f64() * 1e3
    );
    exchanges
}

fn round_trip(c: &mut Criterion) {
    let mut group = c.benchmark_group("round_trip_1m");
    for (name, one_in) in [("few", 200_000), ("many", 10)] {
        let pair = pair_with_differences(one_in);
        let exchanges = whole_session(name, &pair);
        let first = exchanges.first().unwrap();
        let largest = exchanges.iter().max_by_key(|e| e.bytes()).unwrap();
        for (round, exchange) in [("first", first), ("largest", largest)] {
            println!(
                "{name}/{round}: 要求 {} バイト、応答 {} バイト",
                exchange.message.len(),
                exchange.response.len()
            );
            group.bench_function(format!("{name}/{round}/server"), |b| {
                let server = Server::new(&pair.server, limit());
                b.iter(|| server.respond(black_box(&exchange.message)));
            });
            group.bench_function(format!("{name}/{round}/client"), |b| {
                let client = Client::new(&pair.client, limit());
                b.iter(|| client.reconcile(black_box(&exchange.response)));
            });
        }
    }
    group.finish();
}

fn fingerprint(items: &[Item]) -> impl IntoIterator<Item = u8> {
    let mut sum = [0u64; 4];
    for (_, id) in items {
        let mut carry = false;
        for (limb, bytes) in sum.iter_mut().zip(id.as_chunks::<8>().0) {
            (*limb, carry) = limb.carrying_add(u64::from_le_bytes(*bytes), carry);
        }
    }
    let digest = Sha256::new()
        .chain_update(sum.map(u64::to_le_bytes).concat())
        .chain_update(varint(items.len() as u64))
        .finalize();
    digest.into_iter().take(16)
}

fn varint(value: u64) -> Vec<u8> {
    let mut digits = vec![(value & 0x7f) as u8];
    let mut rest = value >> 7;
    while rest > 0 {
        digits.insert(0, (rest & 0x7f) as u8 | 0x80);
        rest >>= 7;
    }
    digits
}

fn message_of_equal_ranges(items: &[Item], seconds: u64) -> Vec<u8> {
    let mut message = vec![0x61];
    let mut last = 0;
    for range in items.chunks((seconds * ITEMS_PER_SECOND) as usize) {
        let end = range.last().unwrap().0 + 1;
        let mut bytes = varint(end - last + 1);
        bytes.extend([0, 1]);
        bytes.extend(fingerprint(range));
        if message.len() + bytes.len() > FRAME_BYTES {
            break;
        }
        message.extend(bytes);
        last = end;
    }
    message
}

fn costliest_message(c: &mut Criterion) {
    let items = oldest_first(ITEMS);
    let set = set_of(&items);
    let message = message_of_equal_ranges(&items, 145);
    let server = Server::new(&set, limit());
    assert_eq!(server.respond(&message), Ok(vec![0x61]));
    println!(
        "一致するフィンガープリントだけの要求: {} バイト",
        message.len()
    );
    let mut group = c.benchmark_group("costliest_1m");
    group.bench_function("equal_fingerprints", |b| {
        b.iter(|| server.respond(black_box(&message)));
    });
    group.finish();
}

criterion_group!(benches, build, round_trip, costliest_message);
criterion_main!(benches);
