use std::hint::black_box;
use std::net::TcpStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use sabotenic_negentropy::{Client as Negentropy, FrameLimit, ItemSet, ItemSetBuilder, Server};
use sabotenic_proto::{Event, hex};
use sabotenic_relay::Relay;
use sabotenic_relay::config::{Config, ListenAddress};
use sabotenic_store::{Durability, Store, StoreOptions};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tungstenite::{Message, WebSocket};

const MAP_SIZE_MIB: usize = 4096;
const EVENTS_PER_WRITE: u64 = 1_000;
const AUTHORS: u64 = 1_000;
const CONTENT_BYTES: usize = 200;
const OLDEST: u64 = 1_700_000_000;
const NOW: u64 = OLDEST + 1_000_000_000;
const BUILDS: usize = 10;
const ROUNDS: usize = 500;
const BUSY_CONNECTIONS: [usize; 4] = [0, 1, 8, 32];
const EMPTY_SET: &str = "6100000200";
const LARGEST_REQUEST: usize = 65_000;
const EVENTS_PER_SECOND: u64 = 2;
const RANGES_IN_LARGEST_REQUEST: u64 = 3_200;

struct Client {
    socket: WebSocket<TcpStream>,
}

impl Client {
    fn connect(relay: &Relay) -> Self {
        let ListenAddress::Tcp(address) = relay.local_addr() else {
            panic!("TCP ポートで待ち受けているはず");
        };
        let stream = TcpStream::connect(address).expect("接続できる");
        stream.set_nodelay(true).expect("設定できる");
        let (socket, _) = tungstenite::client("ws://relay.example/", stream).expect("接続できる");
        Self { socket }
    }

    fn send(&mut self, message: &Value) {
        let message = Message::text(message.to_string());
        self.socket.send(message).expect("送信できる");
    }

    fn wait_for(&mut self, start: &str) -> usize {
        loop {
            if let Message::Text(text) = self.socket.read().expect("受信できる") {
                if text.starts_with(start) {
                    return text.len();
                }
                assert!(text.starts_with("[\"EVENT\""), "{text}");
            }
        }
    }

    fn time_of(&mut self, message: &Value, reply: &str) -> Duration {
        let started = Instant::now();
        self.send(message);
        self.wait_for(reply);
        started.elapsed()
    }
}

fn split_mix(seed: u64) -> u64 {
    let mut x = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn bytes32(n: u64) -> [u8; 32] {
    let mut out = [0; 32];
    let (words, _) = out.as_chunks_mut::<8>();
    for (salt, bytes) in (0..).zip(words) {
        *bytes = split_mix(split_mix(salt) ^ n).to_be_bytes();
    }
    out
}

fn event(n: u64) -> Event {
    Event {
        id: bytes32(n),
        pubkey: bytes32(u64::MAX - n * 7 % AUTHORS),
        created_at: OLDEST + n / EVENTS_PER_SECOND,
        kind: 1,
        tags: vec![],
        content: "x".repeat(CONTENT_BYTES),
        sig: [0; 64],
    }
}

fn fill(dir: &Path, records: u64) {
    let options = StoreOptions {
        durability: Durability::None,
        ..StoreOptions::new(MAP_SIZE_MIB << 20)
    };
    let store = Store::open(dir, &options).expect("ストアを開ける");
    let numbers: Vec<u64> = (0..records).collect();
    for numbers in numbers.chunks(EVENTS_PER_WRITE as usize) {
        let events: Vec<(Event, Vec<u8>)> = numbers
            .iter()
            .map(|n| {
                let event = event(*n);
                let mut json = Vec::new();
                event.write_json(&mut json);
                (event, json)
            })
            .collect();
        let items = events.iter().map(|(event, json)| (event, &json[..]));
        let written = store.write_batch(items, NOW, usize::MAX);
        assert_eq!(
            written.expect("書き込みできる").outcomes.len(),
            events.len()
        );
    }
}

fn config(dir: &Path, records: u64) -> Config {
    let mut config = Config::default();
    config.nips.nip77 = true;
    config.server.listen = std::net::SocketAddr::from(([127, 0, 0, 1], 0)).into();
    config.server.workers = 2;
    config.storage.path = dir.to_owned();
    config.storage.map_size_mib = MAP_SIZE_MIB;
    config.storage.max_query_effort = 0;
    config.limits.max_connections_per_ip = 0;
    config.limits.req_rate_per_sec = 0;
    config.limits.req_burst = 0;
    config.sync.max_records = records as usize;
    config.sync.max_memory_mib = 4096;
    config.sync.max_memory_per_ip_mib = 0;
    config
}

fn report(name: &str, mut times: Vec<Duration>) {
    times.sort_unstable();
    let at = |percent: usize| {
        let place = (times.len() * percent / 100).min(times.len() - 1);
        times[place].as_secs_f64() * 1e3
    };
    println!(
        "{name:<36} {:>9.3} {:>9.3} {:>9.3}",
        at(50),
        at(99),
        at(100)
    );
}

fn repeat(name: &str, count: usize, run: impl FnMut() -> Duration) {
    report(name, std::iter::repeat_with(run).take(count).collect());
}

fn timed<T>(run: impl FnOnce() -> T) -> (T, Duration) {
    let started = Instant::now();
    let result = run();
    (result, started.elapsed())
}

fn collected(records: u64) -> ItemSetBuilder {
    let mut items = ItemSetBuilder::new(records as usize);
    for n in (0..records).rev() {
        let created_at = OLDEST + n / EVENTS_PER_SECOND;
        items.add(created_at, bytes32(n)).expect("追加できる");
    }
    items
}

fn varint(n: u64) -> Vec<u8> {
    let mut digits = vec![(n % 128) as u8];
    let mut rest = n / 128;
    while rest > 0 {
        digits.push((rest % 128) as u8 | 0x80);
        rest /= 128;
    }
    digits.reverse();
    digits
}

fn fingerprint(numbers: std::ops::Range<u64>) -> Vec<u8> {
    let mut sum = [0_u8; 32];
    for n in numbers.clone() {
        let mut carry = 0;
        for (total, byte) in sum.iter_mut().zip(bytes32(n)) {
            let digit = u16::from(*total) + u16::from(byte) + carry;
            *total = digit as u8;
            carry = digit >> 8;
        }
    }
    let count = varint(numbers.end - numbers.start);
    let digest = Sha256::new().chain_update(sum).chain_update(count);
    digest.finalize()[..16].to_vec()
}

fn costliest_request(records: u64) -> Vec<u8> {
    let seconds = (records / EVENTS_PER_SECOND).div_ceil(RANGES_IN_LARGEST_REQUEST);
    let step = seconds * EVENTS_PER_SECOND;
    let mut message = vec![0x61];
    let mut last_bound = 0;
    for start in (0..records).step_by(step as usize) {
        let end = (start + step).min(records);
        let bound = OLDEST + (end - 1) / EVENTS_PER_SECOND + 1;
        let mut range = varint(bound - last_bound + 1);
        range.extend([0, 1]);
        range.extend(fingerprint(start..end));
        if message.len() + range.len() > LARGEST_REQUEST {
            break;
        }
        message.extend(range);
        last_bound = bound;
    }
    message
}

fn measure_parts(records: u64) -> ItemSet {
    let build = || timed(|| collected(records).build()).1 - timed(|| collected(records)).1;
    repeat("整列と部分和（build）", BUILDS, build);
    let dispose = || {
        let set = collected(records).build();
        timed(|| drop(set)).1
    };
    repeat("集合の破棄", BUILDS, dispose);
    let set = collected(records).build();
    let limit = FrameLimit::new(60_000).expect("下限以上");
    let server = Server::new(&set, limit);
    let empty = ItemSetBuilder::new(0).build();
    let first = Negentropy::new(&empty, limit).initiate();
    let costliest = costliest_request(records);
    assert_eq!(server.respond(&costliest), Ok(vec![0x61]));
    println!("  計算の最も多い要求：{} バイト", costliest.len());
    for (name, request) in [
        (
            "respond：差分の無い要求",
            Negentropy::new(&set, limit).initiate(),
        ),
        ("respond：全件が足りない要求", first),
        ("respond：計算の最も多い要求", costliest),
    ] {
        let respond = || timed(|| black_box(server.respond(&request))).1;
        repeat(name, ROUNDS, respond);
    }
    set
}

fn measure_syncs(relay: &Relay, set: &ItemSet, records: u64) {
    let mut client = Client::connect(relay);
    let latest = json!(["REQ", "r", {"limit": 1}]);
    repeat("REQ（limit 1）", ROUNDS, || {
        client.time_of(&latest, "[\"EOSE\"")
    });
    let limit = FrameLimit::new(60_000).expect("下限以上");
    let same = hex::encode(&Negentropy::new(set, limit).initiate());
    let costly = hex::encode(&costliest_request(records));
    let open = json!(["NEG-OPEN", "s", {}, same]);
    repeat("NEG-OPEN（全件）", BUILDS, || {
        client.time_of(&open, "[\"NEG-MSG\"")
    });
    for (name, message) in [
        ("NEG-MSG：差分の無い要求", &same[..]),
        ("NEG-MSG：全件が足りない要求", EMPTY_SET),
        ("NEG-MSG：計算の最も多い要求", &costly),
    ] {
        let message = json!(["NEG-MSG", "s", message]);
        repeat(name, ROUNDS, || client.time_of(&message, "[\"NEG-MSG\""));
    }
}

fn measure_requests_while_syncing(relay: &Relay) {
    for connections in BUSY_CONNECTIONS {
        let is_over = AtomicBool::new(false);
        let built = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..connections {
                scope.spawn(|| {
                    let mut client = Client::connect(relay);
                    let open = json!(["NEG-OPEN", "s", {}, EMPTY_SET]);
                    while !is_over.load(Ordering::Relaxed) {
                        client.time_of(&open, "[\"NEG-MSG\"");
                        built.fetch_add(1, Ordering::Relaxed);
                    }
                });
            }
            let mut client = Client::connect(relay);
            std::thread::sleep(Duration::from_millis(100));
            let latest = json!(["REQ", "r", {"limit": 20}]);
            let started = Instant::now();
            let name = format!("REQ（limit 20）、同期 {connections} 本");
            repeat(&name, ROUNDS, || {
                std::thread::sleep(Duration::from_millis(5));
                client.time_of(&latest, "[\"EOSE\"")
            });
            is_over.store(true, Ordering::Relaxed);
            let secs = started.elapsed().as_secs_f64();
            println!(
                "  この間に構築した集合：{} 個（{secs:.1} 秒）",
                built.load(Ordering::Relaxed)
            );
        });
    }
}

fn wanted_records() -> Vec<u64> {
    let wanted = std::env::var("SYNC_RECORDS").unwrap_or_default();
    let wanted: Vec<u64> = (wanted.split(','))
        .filter_map(|records| records.parse().ok())
        .collect();
    if wanted.is_empty() {
        vec![100_000]
    } else {
        wanted
    }
}

fn main() {
    for records in wanted_records() {
        let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .expect("一時ディレクトリを作成できる");
        fill(dir.path(), records);
        println!("## {records} 件");
        println!("{:<36} {:>9} {:>9} {:>9}", "ms", "p50", "p99", "最長");
        let set = measure_parts(records);
        let relay = Relay::start(config(dir.path(), records)).expect("リレーを起動できる");
        measure_syncs(&relay, &set, records);
        measure_requests_while_syncing(&relay);
        relay.stop().expect("リレーを停止できる");
    }
}
