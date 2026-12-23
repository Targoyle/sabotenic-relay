use std::collections::BTreeSet;
use std::io::Write;
use std::net::TcpStream;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use sabotenic_proto::signing::SigningKey;
use sabotenic_proto::{Event, KIND_GIFT_WRAP, KIND_VANISH, Pubkey, hex};
use sabotenic_store::{Durability, ReadOnlyStore, Stats, Store, StoreOptions};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

use crate::commands::while_running::RunningRelay;
use crate::commands::{run, succeeded};
use crate::common::{Client, hex_id, note, now, temporary_dir, wait_until};
use crate::management::{ADMIN, Admin, TRUE, found_in_every_way, read_to_end, result_of};

const MAP_SIZE_MIB: usize = 128;
const BANNED: u64 = 1;
const OTHER: u64 = 2;
const SENDER: u64 = 3;
const POSTER: u64 = 4;
const MANY: u64 = 20_000;
const REACTION: u16 = 7;
const LONGEST_ERASURE: Duration = Duration::from_secs(60);

fn pubkey(seed: u64) -> Pubkey {
    SigningKey::from_seed(seed).pubkey()
}

fn folder_with_settings() -> TempDir {
    let dir = temporary_dir();
    let settings = format!(
        r#"
[server]
listen = "127.0.0.1:0"
workers = 2
public_url = "wss://relay.example"
[storage]
path = "db"
map_size_mib = {MAP_SIZE_MIB}
write_budget = 32
durability = "no-sync"
expiration_sweep_secs = 1
[search]
memory_mib = 1
[limits]
event_rate_per_sec = 0
event_burst = 0
req_rate_per_sec = 0
req_burst = 0
write_cost_per_sec_per_ip = 0
write_cost_burst_per_ip = 0
[nips]
nip50 = true
nip59 = false
nip62 = true
nip77 = true
nip86 = true
[management]
admins = ["{}"]
state_file = "management.json"
"#,
        hex::encode(&pubkey(ADMIN))
    );
    std::fs::write(dir.path().join("relay.toml"), settings).unwrap();
    dir
}

fn unsigned(seed: u64, created_at: u64, kind: u16, tag: Option<[String; 2]>) -> Event {
    let place = Sha256::new()
        .chain_update(seed.to_be_bytes())
        .chain_update(created_at.to_be_bytes())
        .chain_update(kind.to_be_bytes());
    Event {
        id: place.finalize().into(),
        pubkey: pubkey(seed),
        created_at,
        kind,
        tags: tag.map(Vec::from).into_iter().collect(),
        content: "サボテン".to_owned(),
        sig: [0; 64],
    }
}

fn expiring(seed: u64, created_at: u64, expires_at: u64) -> Event {
    let tag = ["expiration".to_owned(), expires_at.to_string()];
    unsigned(seed, created_at, REACTION, Some(tag))
}

fn fill(folder: &Path, events: &[Event]) {
    let options = StoreOptions {
        durability: Durability::None,
        ..StoreOptions::new(MAP_SIZE_MIB << 20)
    };
    let store = Store::open(folder.join("db"), &options).unwrap();
    for events in events.chunks(1_000) {
        let encoded: Vec<Vec<u8>> = events
            .iter()
            .map(|event| {
                let mut json = Vec::new();
                event.write_json(&mut json);
                json
            })
            .collect();
        let items = events.iter().zip(encoded.iter().map(Vec::as_slice));
        let written = store.write_batch(items, now(), usize::MAX).unwrap();
        assert_eq!(written.outcomes.len(), events.len());
    }
}

fn watch(folder: &Path) -> impl Fn() -> Stats {
    let options = StoreOptions::new(MAP_SIZE_MIB << 20);
    let store = ReadOnlyStore::open(folder.join("db"), &options).unwrap();
    move || store.stats().unwrap()
}

fn unfinished(stats: &Stats) -> u64 {
    stats.erasing_banned + stats.vanishing
}

fn wait_until_erased(stats: impl Fn() -> Stats, expected: usize) {
    let deadline = Instant::now() + LONGEST_ERASURE;
    loop {
        let now = stats();
        if unfinished(&now) + now.removing == 0 && now.events == expected as u64 {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{expected} 件にならない: {now:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn call(relay: &RunningRelay, admin: &mut Admin, method: &str, params: &Value) {
    let mut stream = TcpStream::connect(&relay.address).unwrap();
    stream.write_all(&admin.request(method, params)).unwrap();
    assert_eq!(result_of(&read_to_end(stream)), TRUE, "{method}");
}

fn exported(folder: &Path) -> Vec<Value> {
    let output = succeeded(run(folder, &["export"]));
    let lines = std::str::from_utf8(&output.stdout).unwrap().lines();
    lines
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn ids_of<'e>(events: impl IntoIterator<Item = &'e Value>) -> BTreeSet<String> {
    let id_of = |event: &Value| event["id"].as_str().unwrap().to_owned();
    events.into_iter().map(id_of).collect()
}

fn found(client: &mut Client, filter: Value) -> Vec<Value> {
    let events = client.query("found", filter);
    client.close_subscription("found");
    events
}

fn expiration_of(event: &Value) -> u64 {
    event["tags"][0][1].as_str().unwrap().parse().unwrap()
}

#[test]
fn 禁止による消去に_消去依頼と読み取りと書き出しと期限切れが重なっても_消したイベントは混ざらない()
{
    const KEPT: u64 = 200;
    const WRAPS: u64 = 20;
    const EXPIRING: u64 = 300;
    let dir = folder_with_settings();
    let start = now() - 2 * MANY;
    let banned = hex::encode(&pubkey(BANNED));
    let kept: Vec<Event> = (0..KEPT)
        .map(|n| unsigned(OTHER, start + n, 1, None))
        .collect();
    let to_banned = |n| {
        let tag = ["p".to_owned(), banned.clone()];
        unsigned(SENDER, start + n, KIND_GIFT_WRAP, Some(tag))
    };
    let soon = now() + 2;
    let mut events = kept.clone();
    events.extend((0..WRAPS).map(to_banned));
    events.extend((0..EXPIRING).map(|n| expiring(OTHER, start + n, soon + n % 3)));
    events.extend((0..MANY).map(|n| match n % 10 {
        0 => unsigned(BANNED, start + n, 1, None),
        1 => expiring(BANNED, start + n, soon + n % 3),
        _ => unsigned(BANNED, start + n, REACTION, None),
    }));
    fill(dir.path(), &events);

    let of_banned = json!({"authors": [banned], "kinds": [1, REACTION]});
    let of_kept = json!({"authors": [hex::encode(&pubkey(OTHER))], "kinds": [1]});
    let of_expiring = json!({"authors": [hex::encode(&pubkey(OTHER))], "kinds": [REACTION]});
    let wraps = json!({"kinds": [KIND_GIFT_WRAP], "#p": [banned]});
    let relay = RunningRelay::start(dir.path());
    let mut client = relay.connect();
    wait_until("検索で見つかる", || {
        found_in_every_way(&mut client, &of_kept) == [KEPT; 4]
    });
    let stats = watch(dir.path());

    let mut admin = Admin::new();
    call(&relay, &mut admin, "banpubkey", &json!([banned]));
    assert_eq!(found(&mut client, wraps.clone()).len(), WRAPS as usize);
    let tag = vec!["relay".to_owned(), "ALL_RELAYS".to_owned()];
    let request = SigningKey::from_seed(BANNED).sign_event(now(), KIND_VANISH, vec![tag], "");
    let has_vanished = AtomicBool::new(false);
    let posted = Mutex::new(Vec::new());
    let repeat_while_erasing = |step: &mut dyn FnMut()| {
        let mut rounds = 0;
        while unfinished(&stats()) > 0 {
            step();
            rounds += 1;
        }
        rounds
    };
    let rounds = std::thread::scope(|scope| {
        let reading = scope.spawn(|| {
            let mut client = relay.connect();
            repeat_while_erasing(&mut || {
                let vanished = has_vanished.load(Ordering::Acquire);
                assert_eq!(found_in_every_way(&mut client, &of_banned), [0; 4]);
                assert_eq!(found_in_every_way(&mut client, &of_kept), [KEPT; 4]);
                let asked_at = now();
                for event in found(&mut client, of_expiring.clone()) {
                    assert!(expiration_of(&event) >= asked_at, "{event}");
                }
                let wraps = found(&mut client, wraps.clone());
                assert!(!vanished || wraps.is_empty(), "{wraps:?}");
            })
        });
        let exporting = scope.spawn(|| {
            let kept: BTreeSet<String> = kept.iter().map(hex_id).collect();
            repeat_while_erasing(&mut || {
                let vanished = has_vanished.load(Ordering::Acquire);
                let events = exported(dir.path());
                assert!(ids_of(&events).is_superset(&kept));
                for event in events {
                    let is_of_banned = event["pubkey"] == banned && event["kind"] != KIND_VANISH;
                    let is_wrap = event["kind"] == KIND_GIFT_WRAP;
                    assert!(!is_of_banned && !(vanished && is_wrap), "{event}");
                }
                succeeded(run(dir.path(), &["check-database"]));
            })
        });
        let posting = scope.spawn(|| {
            let mut client = relay.connect();
            repeat_while_erasing(&mut || {
                let mut posted = posted.lock().unwrap();
                let created_at = start + posted.len() as u64;
                let accepted = note(POSTER, created_at, "x");
                client.publish_accepted(&accepted);
                posted.push(hex_id(&accepted));
                let (is_accepted, message) = client.publish(&note(BANNED, created_at, "x"));
                assert!(
                    !is_accepted && message.starts_with("blocked: "),
                    "{message}"
                );
            })
        });
        client.publish_accepted(&request);
        has_vanished.store(true, Ordering::Release);
        let overlapping = stats();
        assert_eq!(
            (overlapping.erasing_banned, overlapping.vanishing),
            (1, 1),
            "{overlapping:?}"
        );
        [reading, exporting, posting].map(|thread| thread.join().unwrap())
    });
    assert!(rounds.iter().all(|rounds| *rounds > 0), "{rounds:?}");

    let mut expected: BTreeSet<String> = kept.iter().chain([&request]).map(hex_id).collect();
    expected.extend(posted.into_inner().unwrap());
    wait_until_erased(&stats, expected.len());
    call(&relay, &mut Admin::new(), "unbanpubkey", &json!([banned]));
    let (is_accepted, message) = client.publish(&note(BANNED, start, "x"));
    assert!(!is_accepted);
    assert_eq!(
        message,
        "blocked: this event was erased by a request to vanish"
    );
    let later = note(BANNED, request.created_at + 1, "x");
    client.publish_accepted(&later);
    expected.insert(hex_id(&later));
    drop(client);
    relay.stop();
    succeeded(run(dir.path(), &["check-database"]));
    assert_eq!(ids_of(&exported(dir.path())), expected);
}

#[test]
fn 消去の途中で強制終了を繰り返しても続きから消し終え_解除してから投稿し直したイベントは残る() {
    const POSTED_AGAIN: u64 = 10;
    let dir = folder_with_settings();
    let start = now() - 2 * MANY;
    let banned = hex::encode(&pubkey(BANNED));
    let again: Vec<Event> = (0..POSTED_AGAIN)
        .map(|n| note(BANNED, start + n * MANY / POSTED_AGAIN, "サボテン"))
        .collect();
    let other = unsigned(OTHER, start, 1, None);
    let mut events = vec![other.clone()];
    events.extend((0..MANY).map(|n| unsigned(BANNED, start + n, REACTION, None)));
    events.extend_from_slice(&again);
    fill(dir.path(), &events);

    let mut relay = RunningRelay::start(dir.path());
    let stats = watch(dir.path());
    let mut admin = Admin::new();
    for method in ["banpubkey", "unbanpubkey"] {
        call(&relay, &mut admin, method, &json!([banned]));
    }
    let mut client = relay.connect();
    for event in &again {
        client.publish_accepted(event);
    }
    drop(client);
    let again: BTreeSet<String> = again.iter().map(hex_id).collect();
    let check = |relay: &RunningRelay| {
        let events = found(&mut relay.connect(), json!({"authors": [banned]}));
        assert_eq!(ids_of(&events), again);
    };
    let mut kills = 0;
    while kills < 3 && stats().erasing_banned > 0 {
        let left = stats().events;
        drop(relay);
        kills += 1;
        relay = RunningRelay::start(dir.path());
        check(&relay);
        wait_until("続きから消す", || stats().events < left);
    }
    assert!(kills > 0);
    let mut expected = again.clone();
    expected.insert(hex_id(&other));
    wait_until_erased(&stats, expected.len());
    check(&relay);
    relay.stop();
    succeeded(run(dir.path(), &["check-database"]));
    assert_eq!(ids_of(&exported(dir.path())), expected);
}
