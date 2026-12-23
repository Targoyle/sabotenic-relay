#[path = "../../search/benches/common/mod.rs"]
mod corpus;

use std::net::TcpStream;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use corpus::{Corpus, QUERIES, SEED, wanted_docs};
use sabotenic_proto::Event;
use sabotenic_proto::signing::SigningKey;
use sabotenic_relay::Relay;
use sabotenic_relay::config::{Config, ListenAddress};
use sabotenic_store::{Store, StoreOptions};
use serde_json::{Value, json};
use tungstenite::{Message, WebSocket};

const MIB: usize = 1024 * 1024;
const AUTHORS: u64 = 1_000;
const EVENTS_PER_WRITE: usize = 1_000;
const ROUNDS: usize = 200;
const PUBLISHED: usize = 100;
const MARK: &str = "等間隔に置いた目印";
const MARKS: u64 = 200;
const LONGEST_WAIT_FOR_INDEXER: u64 = 100;
const IMPOSSIBLE_UNTIL: u64 = 1;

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

    fn send(&mut self, message: String) {
        self.socket
            .send(Message::text(message))
            .expect("送信できる");
    }

    fn recv(&mut self) -> Message {
        self.socket.read().expect("受信できる")
    }

    fn count_found(&mut self, filter: &Value) -> usize {
        self.send(json!(["REQ", "s", filter]).to_string());
        let mut events = 0;
        loop {
            let Message::Text(text) = self.recv() else {
                continue;
            };
            match text.as_str().get(..8) {
                Some("[\"EVENT\"") => events += 1,
                Some("[\"EOSE\",") => return events,
                _ => panic!("EVENT か EOSE のはず: {text}"),
            }
        }
    }

    fn publish(&mut self, event: &Event) {
        let mut json = b"[\"EVENT\",".to_vec();
        event.write_json(&mut json);
        json.push(b']');
        self.send(String::from_utf8(json).expect("JSON は UTF-8"));
        let Message::Text(reply) = self.recv() else {
            panic!("OK のはず");
        };
        assert!(reply.contains(",true,"), "{reply}");
    }
}

fn config(dir: &Path) -> Config {
    let mut config = Config::default();
    config.server.listen = std::net::SocketAddr::from(([127, 0, 0, 1], 0)).into();
    config.server.workers = 2;
    config.storage.path = dir.to_owned();
    config.search.enabled = true;
    config.limits.event_rate_per_sec = 0;
    config.limits.event_burst = 0;
    config.limits.req_rate_per_sec = 0;
    config.limits.req_burst = 0;
    config
}

fn now() -> u64 {
    let since_epoch = SystemTime::now().duration_since(UNIX_EPOCH);
    since_epoch.expect("システム時刻が取得できる").as_secs()
}

fn is_marked(n: u64, docs: u64) -> bool {
    n.is_multiple_of(docs / MARKS) || n + 1 == docs
}

fn fill(dir: &Path, corpus: &Corpus, docs: u64) -> usize {
    let config = Config::default();
    let store = Store::open(dir, &StoreOptions::new(config.map_size())).expect("ストアを開ける");
    let keys: Vec<SigningKey> = (0..AUTHORS).map(SigningKey::from_seed).collect();
    let start = now() - docs - 1_000;
    let mut content_bytes = 0;
    let numbers: Vec<u64> = (0..docs).collect();
    for numbers in numbers.chunks(EVENTS_PER_WRITE) {
        let events: Vec<(Event, Vec<u8>)> = numbers
            .iter()
            .map(|n| {
                let content = if is_marked(*n, docs) {
                    MARK.to_owned()
                } else {
                    corpus.post(*n)
                };
                content_bytes += content.len();
                let key = &keys[(n * 7 % AUTHORS) as usize];
                let event = key.sign_event(start + n, 1, vec![], content);
                let mut json = Vec::new();
                event.write_json(&mut json);
                (event, json)
            })
            .collect();
        let items = events.iter().map(|(event, json)| (event, &json[..]));
        let written = store
            .write_batch(items, now(), usize::MAX)
            .expect("バッチ書き込みできる");
        assert_eq!(written.outcomes.len(), events.len());
    }
    content_bytes
}

fn start(dir: &Path, docs: u64) -> (Relay, Client, Duration) {
    let started = Instant::now();
    let relay = Relay::start(config(dir)).expect("リレーを起動できる");
    let mut client = Client::connect(&relay);
    let marks = (0..docs).filter(|n| is_marked(*n, docs)).count();
    let marked = json!({"search": MARK});
    while client.count_found(&marked) < marks {
        std::thread::sleep(Duration::from_millis(2));
    }
    (relay, client, started.elapsed())
}

fn segments(dir: &Path) -> (usize, u64) {
    let entries = std::fs::read_dir(dir.join("search")).expect("ディレクトリを読める");
    let sizes: Vec<u64> = entries
        .map(|entry| entry.expect("エントリを読める"))
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "segment"))
        .map(|entry| entry.metadata().expect("メタデータを読める").len())
        .collect();
    (sizes.len(), sizes.iter().sum())
}

fn in_millis(time: Duration) -> f64 {
    time.as_secs_f64() * 1e3
}

fn report(name: &str, mut times: Vec<Duration>, note: &str) {
    times.sort_unstable();
    let at = |percent: usize| in_millis(times[(times.len() * percent / 100).min(times.len() - 1)]);
    println!(
        "{name:<28} {:>9.3} {:>9.3} {:>9.3}  {note}",
        at(50),
        at(99),
        at(100)
    );
}

fn measure_query(client: &mut Client, name: &str, filter: &Value) {
    let mut found = 0;
    let times = (0..ROUNDS)
        .map(|_| {
            let started = Instant::now();
            found = client.count_found(filter);
            started.elapsed()
        })
        .collect();
    report(name, times, &format!("{found} 件"));
}

fn measure_time_until_found(client: &mut Client) {
    let key = SigningKey::from_seed(AUTHORS + 1);
    let mut until_accepted = Vec::new();
    let mut until_found = Vec::new();
    for n in 0..PUBLISHED {
        let word = format!("届いた目印{n:04}番");
        let event = key.sign_event(now(), 1, vec![], word.clone());
        let sent = Instant::now();
        client.publish(&event);
        let accepted = Instant::now();
        until_accepted.push(accepted - sent);
        while client.count_found(&json!({"search": word})) == 0 {
            std::thread::sleep(Duration::from_millis(1));
        }
        until_found.push(accepted.elapsed());
        std::thread::sleep(Duration::from_millis(
            n as u64 * 37 % LONGEST_WAIT_FOR_INDEXER,
        ));
    }
    report("EVENT から OK まで", until_accepted, "");
    report("OK から見つかるまで", until_found, "");
}

fn main() {
    for docs in wanted_docs() {
        let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .expect("一時ディレクトリを作成できる");
        let corpus = Corpus::new(SEED);
        let content_bytes = fill(dir.path(), &corpus, docs);
        println!(
            "## {docs} 件（本文 {:.1} MiB）",
            content_bytes as f64 / MIB as f64
        );

        let (relay, mut client, time) = start(dir.path(), docs);
        let (count, bytes) = segments(dir.path());
        println!(
            "インデックス作成完了まで {:.2} 秒（毎秒 {:.0} 件）、セグメント {count} 個、{:.1} MiB",
            time.as_secs_f64(),
            docs as f64 / time.as_secs_f64(),
            bytes as f64 / MIB as f64
        );
        drop(client);
        relay.stop().expect("リレーを停止できる");
        let (relay, again, time) = start(dir.path(), docs);
        client = again;
        println!("再起動後に検索可能になるまで {:.1} ms", in_millis(time));

        println!("{:<28} {:>9} {:>9} {:>9}", "ms", "p50", "p99", "最長");
        measure_query(
            &mut client,
            "検索なし limit 100",
            &json!({"kinds": [1], "limit": 100}),
        );
        for limit in [100, 500] {
            for (name, text) in QUERIES {
                let filter = json!({"search": text, "limit": limit});
                measure_query(&mut client, &format!("{name} limit {limit}"), &filter);
            }
        }
        let unmatched = json!({"search": "の", "until": IMPOSSIBLE_UNTIL});
        measure_query(&mut client, "候補がすべて条件に合わない", &unmatched);
        measure_time_until_found(&mut client);
        relay.stop().expect("リレーを停止できる");
    }
}
