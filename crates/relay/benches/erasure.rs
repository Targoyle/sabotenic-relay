use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use sabotenic_proto::signing::SigningKey;
use sabotenic_proto::{Event, Pubkey, hex};
use sabotenic_store::{Durability, ReadOnlyStore, Store, StoreOptions};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tungstenite::{Message, WebSocket};

const MAP_SIZE_MIB: usize = 1024;
const EVENTS_PER_WRITE: u64 = 1_000;
const OTHERS: u64 = 100_000;
const OTHER_AUTHORS: u64 = 1_000;
const CONTENT_BYTES: usize = 200;
const BANNED: u64 = 1_000_001;
const POSTER: u64 = 1_000_002;
const ADMIN: u64 = 1_000_003;
const PAUSE: Duration = Duration::from_millis(5);
const WARM_UP: Duration = Duration::from_secs(1);
const IDLE: Duration = Duration::from_secs(5);
const LONGEST_ERASURE: Duration = Duration::from_secs(120);

struct Client(WebSocket<TcpStream>);

impl Client {
    fn connect(address: &str) -> Self {
        let stream = TcpStream::connect(address).expect("接続できる");
        stream.set_nodelay(true).expect("設定できる");
        let (socket, _) = tungstenite::client("ws://relay.example/", stream).expect("接続できる");
        Self(socket)
    }

    fn time_of(&mut self, message: String, reply: &str) -> Duration {
        let started = Instant::now();
        self.0.send(Message::text(message)).expect("送信できる");
        loop {
            if let Message::Text(text) = self.0.read().expect("受信できる") {
                if text.starts_with(reply) {
                    assert!(!text.contains(",false,"), "{text}");
                    return started.elapsed();
                }
                assert!(text.starts_with("[\"EVENT\""), "{text}");
            }
        }
    }
}

struct RunningRelay {
    process: Child,
    address: String,
}

impl RunningRelay {
    fn start(folder: &Path) -> Self {
        let compared = std::env::var_os("RELAY_BINARY");
        let built = env!("CARGO_BIN_EXE_sabotenic-relay").into();
        let mut process = Command::new(compared.unwrap_or(built))
            .args(["--config", "relay.toml"])
            .current_dir(folder)
            .stderr(Stdio::piped())
            .spawn()
            .expect("リレーを起動できる");
        let log = process.stderr.take().expect("標準エラーを読める");
        let mut lines = BufReader::new(log).lines().map_while(Result::ok);
        let address = lines
            .find_map(|line| {
                let mut words = line.split_whitespace();
                words.find_map(|word| word.strip_prefix("address=").map(str::to_owned))
            })
            .expect("待ち受けを始める");
        std::thread::spawn(move || lines.for_each(drop));
        Self { process, address }
    }

    fn ban(&self, pubkey: &Pubkey) {
        let body = json!({"method": "banpubkey", "params": [hex::encode(pubkey)]}).to_string();
        let tag = |name: &str, value: &str| vec![name.to_owned(), value.to_owned()];
        let payload = hex::encode(Sha256::digest(&body).as_slice());
        let tags = vec![
            tag("u", "wss://relay.example/"),
            tag("method", "POST"),
            tag("payload", &payload),
        ];
        let event = SigningKey::from_seed(ADMIN).sign_event(now(), 27235, tags, "");
        let request = format!(
            "POST / HTTP/1.1\r\nHost: relay.example\r\nContent-Type: application/nostr+json+rpc\r\n\
             Content-Length: {}\r\nAuthorization: Nostr {}\r\n\r\n{body}",
            body.len(),
            STANDARD.encode(json_of(&event))
        );
        let mut stream = TcpStream::connect(&self.address).expect("接続できる");
        stream.write_all(request.as_bytes()).expect("送信できる");
        let mut response = String::new();
        stream.read_to_string(&mut response).expect("受信できる");
        assert!(response.ends_with(r#"{"result":true}"#), "{response}");
    }
}

impl Drop for RunningRelay {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

fn now() -> u64 {
    let since_epoch = SystemTime::now().duration_since(UNIX_EPOCH);
    since_epoch.expect("1970 年より後").as_secs()
}

fn json_of(event: &Event) -> Vec<u8> {
    let mut json = Vec::new();
    event.write_json(&mut json);
    json
}

fn author(n: u64) -> Pubkey {
    Sha256::digest(n.to_be_bytes()).into()
}

fn stored(n: u64, pubkey: Pubkey, created_at: u64) -> Event {
    Event {
        id: Sha256::digest([n.to_be_bytes(), u64::MAX.to_be_bytes()].concat()).into(),
        pubkey,
        created_at,
        kind: 1,
        tags: vec![],
        content: "x".repeat(CONTENT_BYTES),
        sig: [0; 64],
    }
}

fn fill(folder: &Path, erased: u64) {
    let options = StoreOptions {
        durability: Durability::None,
        ..StoreOptions::new(MAP_SIZE_MIB << 20)
    };
    let store = Store::open(folder.join("db"), &options).expect("ストアを開ける");
    let banned = SigningKey::from_seed(BANNED).pubkey();
    let total = OTHERS + erased;
    let oldest = now() - total;
    let numbers: Vec<u64> = (0..total).collect();
    for numbers in numbers.chunks(EVENTS_PER_WRITE as usize) {
        let events: Vec<(Event, Vec<u8>)> = numbers
            .iter()
            .map(|n| {
                let is_other = n * OTHERS / total != (n + 1) * OTHERS / total;
                let pubkey = if is_other {
                    author(n % OTHER_AUTHORS)
                } else {
                    banned
                };
                let event = stored(*n, pubkey, oldest + n);
                let json = json_of(&event);
                (event, json)
            })
            .collect();
        let items = events.iter().map(|(event, json)| (event, &json[..]));
        let written = store.write_batch(items, now(), usize::MAX);
        let outcomes = written.expect("書き込みできる").outcomes;
        assert_eq!(outcomes.len(), events.len());
    }
    store.sync().expect("同期できる");
}

fn write_settings(folder: &Path, write_budget: usize) {
    let admin = hex::encode(&SigningKey::from_seed(ADMIN).pubkey());
    let settings = format!(
        r#"
[server]
listen = "127.0.0.1:0"
workers = 2
public_url = "wss://relay.example"
[storage]
path = "db"
map_size_mib = {MAP_SIZE_MIB}
write_budget = {write_budget}
[limits]
event_rate_per_sec = 0
event_burst = 0
req_rate_per_sec = 0
req_burst = 0
write_cost_per_sec_per_ip = 0
write_cost_burst_per_ip = 0
max_stored_mib_per_day_per_ip = 0
[nips]
nip86 = true
[management]
admins = ["{admin}"]
state_file = "management.json"
"#
    );
    std::fs::write(folder.join("relay.toml"), settings).expect("書き込みできる");
}

fn report(name: &str, mut times: Vec<Duration>) {
    times.sort_unstable();
    let at = |percent: usize| {
        let place = (times.len() * percent / 100).min(times.len() - 1);
        times[place].as_secs_f64() * 1e3
    };
    println!(
        "{name:<28} {:>9.2} {:>9.2} {:>9.2} {:>7}",
        at(50),
        at(99),
        at(100),
        times.len()
    );
}

fn measure(situation: &str, address: &str, first_note: u64, wait: impl FnOnce()) {
    let is_over = AtomicBool::new(false);
    let repeat = |time: &mut dyn FnMut(u64) -> Duration| {
        let mut times = Vec::new();
        while !is_over.load(Ordering::Relaxed) {
            times.push(time(times.len() as u64));
            std::thread::sleep(PAUSE);
        }
        times
    };
    let (requests, notes) = std::thread::scope(|scope| {
        let requests = scope.spawn(|| {
            let mut client = Client::connect(address);
            repeat(&mut |n| {
                let filter =
                    json!({"authors": [hex::encode(&author(n % OTHER_AUTHORS))], "limit": 20});
                client.time_of(json!(["REQ", "r", filter]).to_string(), "[\"EOSE\"")
            })
        });
        let notes = scope.spawn(|| {
            let mut client = Client::connect(address);
            let key = SigningKey::from_seed(POSTER);
            repeat(&mut |n| {
                let content = (first_note + n).to_string();
                let event = key.sign_event(now(), 1, vec![], content);
                let event: Value = serde_json::from_slice(&json_of(&event)).expect("JSON になる");
                client.time_of(json!(["EVENT", event]).to_string(), "[\"OK\"")
            })
        });
        wait();
        is_over.store(true, Ordering::Relaxed);
        [requests, notes]
            .map(|thread| thread.join().expect("計測できる"))
            .into()
    });
    report(&format!("REQ（limit 20）、{situation}"), requests);
    report(&format!("EVENT、{situation}"), notes);
}

fn numbers_in(variable: &str, default: u64) -> Vec<u64> {
    let wanted = std::env::var(variable).unwrap_or_default();
    let wanted: Vec<u64> = (wanted.split(',')).filter_map(|n| n.parse().ok()).collect();
    if wanted.is_empty() {
        vec![default]
    } else {
        wanted
    }
}

fn main() {
    for erased in numbers_in("ERASED_EVENTS", 100_000) {
        for write_budget in numbers_in("WRITE_BUDGETS", 4_096) {
            let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR"))
                .expect("一時ディレクトリを作成できる");
            fill(dir.path(), erased);
            write_settings(dir.path(), write_budget as usize);
            let relay = RunningRelay::start(dir.path());
            let options = StoreOptions::new(MAP_SIZE_MIB << 20);
            let store =
                ReadOnlyStore::open(dir.path().join("db"), &options).expect("ストアを開ける");
            println!("## 消去 {erased} 件、write_budget {write_budget}");
            println!(
                "{:<28} {:>9} {:>9} {:>9} {:>7}",
                "ms", "p50", "p99", "最長", "回数"
            );
            measure("準備", &relay.address, 0, || std::thread::sleep(WARM_UP));
            measure("消去なし", &relay.address, 1 << 32, || {
                std::thread::sleep(IDLE);
            });
            let mut took = Duration::ZERO;
            measure("消去中", &relay.address, 2 << 32, || {
                let started = Instant::now();
                relay.ban(&SigningKey::from_seed(BANNED).pubkey());
                println!(
                    "banpubkey の応答：{:.1} ms",
                    started.elapsed().as_secs_f64() * 1e3
                );
                while store.stats().expect("統計を読める").erasing_banned > 0 {
                    assert!(started.elapsed() < LONGEST_ERASURE, "消去が終わらない");
                    std::thread::sleep(PAUSE);
                }
                took = started.elapsed();
            });
            println!("消去が終わるまで：{:.2} 秒", took.as_secs_f64());
        }
    }
}
