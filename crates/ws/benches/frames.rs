use std::hint::black_box;

use criterion::{BatchSize, Criterion, Throughput, criterion_group, criterion_main};
use sabotenic_ws::{Decoder, DecoderConfig, Message, OpCode, apply_mask, client, encode_header};

const KEY: [u8; 4] = [0x37, 0xfa, 0x21, 0x3d];

const READ_BUFFER: usize = 64 * 1024;

fn frames(text: &str, total: usize) -> (Vec<u8>, u64) {
    let mut one = Vec::new();
    client::encode_text(&mut one, text, KEY);
    let count = (total / one.len()).max(1);
    (one.repeat(count), count as u64)
}

fn decode_all(bytes: &mut [u8], chunk: usize) -> usize {
    let mut decoder = Decoder::new(DecoderConfig {
        max_message_bytes: 2 << 20,
        ..DecoderConfig::default()
    });
    let mut total = 0;
    for mut input in bytes.chunks_mut(chunk) {
        while let Some(message) = decoder.decode(&mut input).unwrap() {
            if let Message::Text(text) = black_box(message) {
                total += text.len();
            }
        }
    }
    total
}

fn decode(c: &mut Criterion) {
    let ascii = "a".repeat(500);
    let japanese = "あ".repeat(167);
    let large = "a".repeat(1 << 20);
    let cases = [
        ("ascii_500B", &ascii, READ_BUFFER, READ_BUFFER),
        ("japanese_501B", &japanese, READ_BUFFER, READ_BUFFER),
        ("ascii_500B_split_1460", &ascii, READ_BUFFER, 1460),
        ("ascii_1MiB_in_64KiB_reads", &large, 1, READ_BUFFER),
    ];

    let mut group = c.benchmark_group("decode_messages");
    for (name, text, total, chunk) in cases {
        let (bytes, count) = frames(text, total);
        group.throughput(Throughput::Elements(count));
        group.bench_function(name, |b| {
            b.iter_batched_ref(
                || bytes.clone(),
                |bytes| decode_all(bytes, chunk),
                BatchSize::LargeInput,
            );
        });
    }
    group.finish();

    let mut group = c.benchmark_group("decode_bytes");
    for (name, text, total, chunk) in cases {
        let (bytes, _) = frames(text, total);
        group.throughput(Throughput::Bytes(bytes.len() as u64));
        group.bench_function(name, |b| {
            b.iter_batched_ref(
                || bytes.clone(),
                |bytes| decode_all(bytes, chunk),
                BatchSize::LargeInput,
            );
        });
    }
    group.finish();
}

fn mask(c: &mut Criterion) {
    let mut group = c.benchmark_group("mask");
    for size in [500, 16 * 1024, 1 << 20] {
        let mut data = vec![b'a'; size];
        group.throughput(Throughput::Bytes(size as u64));
        group.bench_function(format!("{size}B"), |b| {
            b.iter(|| apply_mask(black_box(&mut data), black_box(KEY)));
        });
    }
    group.finish();
}

fn header(c: &mut Criterion) {
    let mut group = c.benchmark_group("encode_header");
    group.throughput(Throughput::Elements(1));
    for len in [100, 500, 70_000] {
        group.bench_function(format!("{len}B"), |b| {
            b.iter(|| encode_header(black_box(OpCode::Text), black_box(len), black_box(true)));
        });
    }
    group.finish();
}

fn request(c: &mut Criterion) {
    let head = b"GET / HTTP/1.1\r\nHost: relay.example\r\nUser-Agent: bench/1.0\r\n\
        Upgrade: websocket\r\nConnection: Upgrade\r\nOrigin: https://client.example\r\n\
        Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
        Sec-WebSocket-Extensions: permessage-deflate; client_max_window_bits\r\n\
        X-Forwarded-For: 198.51.100.1\r\n\r\n";
    c.bench_function("handshake", |b| {
        let mut out = Vec::with_capacity(256);
        b.iter(|| {
            out.clear();
            let request = sabotenic_ws::parse_request(black_box(head), 8192)
                .unwrap()
                .unwrap();
            let upgrade = request.upgrade().unwrap().unwrap();
            upgrade.write_response(&mut out, &[]).unwrap();
            out.len()
        });
    });
}

criterion_group!(benches, decode, mask, header, request);
criterion_main!(benches);
