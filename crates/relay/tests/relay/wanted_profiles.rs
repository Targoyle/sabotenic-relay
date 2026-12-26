use std::io::ErrorKind;
use std::os::unix::net::UnixDatagram;
use std::path::PathBuf;

use sabotenic_proto::Event;
use sabotenic_proto::signing::SigningKey;
use sabotenic_relay::config::ListenAddress;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::common::{PATIENCE, TestRelay, author, hex_id, note, now};
use crate::metrics::read_metrics;

const NOTICES: &str = "sabotenic_profile_notices_total";

struct Fetcher {
    socket: Option<UnixDatagram>,
    path: PathBuf,
    _dir: TempDir,
}

impl Fetcher {
    fn absent() -> Self {
        let dir = tempfile::tempdir().unwrap();
        Self {
            socket: None,
            path: dir.path().join("wanted.sock"),
            _dir: dir,
        }
    }

    fn start(&mut self) {
        let socket = UnixDatagram::bind(&self.path).unwrap();
        socket.set_read_timeout(Some(PATIENCE)).unwrap();
        self.socket = Some(socket);
    }

    fn stop(&mut self) {
        self.socket = None;
        std::fs::remove_file(&self.path).unwrap();
    }

    fn wanted(&self) -> Vec<u8> {
        let mut datagram = [0; 4096];
        let length = self.socket.as_ref().unwrap().recv(&mut datagram).unwrap();
        datagram[..length].to_vec()
    }

    fn heard_nothing(&self) -> bool {
        let socket = self.socket.as_ref().unwrap();
        socket.set_nonblocking(true).unwrap();
        let heard = socket.recv(&mut [0; 4096]);
        socket.set_nonblocking(false).unwrap();
        matches!(heard, Err(error) if error.kind() == ErrorKind::WouldBlock)
    }
}

fn relay_notifying(fetcher: &Fetcher) -> TestRelay {
    TestRelay::start(|config| {
        config.profiles.wanted_socket = Some(ListenAddress::Unix(fetcher.path.clone()));
        config.profiles.max_authors = 2;
        config.metrics.listen = Some("127.0.0.1:0".to_owned().try_into().unwrap());
    })
}

fn profile(seed: u64) -> Event {
    SigningKey::from_seed(seed).sign_event(now(), 0, vec![], "{\"name\":\"a\"}")
}

fn profiles_of(authors: &[&Event]) -> Value {
    let authors: Vec<String> = authors.iter().map(|event| author(event)).collect();
    json!({"kinds": [0], "authors": authors})
}

#[test]
fn プロフィールの問い合わせを通知し_後から届いたプロフィールを購読中の接続へ配信する() {
    let mut fetcher = Fetcher::absent();
    fetcher.start();
    let relay = relay_notifying(&fetcher);
    let profile = profile(1);
    let mut client = relay.connect();
    assert!(client.query("people", profiles_of(&[&profile])).is_empty());
    assert_eq!(fetcher.wanted(), profile.pubkey);

    relay.connect().publish_accepted(&profile);
    let delivered = client.recv();
    assert_eq!(delivered[0], "EVENT");
    assert_eq!(delivered[2]["id"], hex_id(&profile));

    let stored = client.query("again", profiles_of(&[&profile, &note(2, 1, "")]));
    assert_eq!(stored.len(), 1);
    let both = [profile.pubkey, note(2, 1, "").pubkey].concat();
    assert_eq!(fetcher.wanted(), both);
}

#[test]
fn 投稿の問い合わせと_公開鍵の多い問い合わせと_拒否した問い合わせは通知しない() {
    let mut fetcher = Fetcher::absent();
    fetcher.start();
    let relay = relay_notifying(&fetcher);
    let [a, b, c] = [1, 2, 3].map(|seed| note(seed, 1, ""));
    let mut client = relay.connect();
    client.query("posts", json!({"kinds": [1], "authors": [author(&a)]}));
    client.query("many", profiles_of(&[&a, &b, &c]));
    client.send(json!(["REQ", "x".repeat(1000), profiles_of(&[&a])]));
    client.send(json!(["COUNT", "count", profiles_of(&[&a])]));
    while client.recv()[0] != "COUNT" {}
    assert!(fetcher.heard_nothing());
    assert_eq!(read_metrics(&relay).sum(NOTICES), 0.0);
}

#[test]
fn 受信側がいなくても問い合わせに応答し_受信側が起動すれば通知を再開する() {
    let mut fetcher = Fetcher::absent();
    let relay = relay_notifying(&fetcher);
    let someone = note(1, 1, "");
    let mut client = relay.connect();
    client.query("absent", profiles_of(&[&someone]));
    fetcher.start();
    client.query("present", profiles_of(&[&someone]));
    assert_eq!(fetcher.wanted(), someone.pubkey);
    fetcher.stop();
    client.query("gone", profiles_of(&[&someone]));
    fetcher.start();
    client.query("back", profiles_of(&[&someone]));
    assert_eq!(fetcher.wanted(), someone.pubkey);

    let page = read_metrics(&relay);
    assert_eq!(page.labeled(NOTICES, "sent"), 2.0);
    assert_eq!(page.labeled(NOTICES, "dropped"), 2.0);
}

#[test]
fn 受信側が読まずに受信バッファが満杯でも_問い合わせに応答する() {
    let mut fetcher = Fetcher::absent();
    fetcher.start();
    let relay = relay_notifying(&fetcher);
    let mut client = relay.connect();
    let someone = note(1, 1, "");
    let mut asked = 0.0;
    while read_metrics(&relay).labeled(NOTICES, "dropped") == 0.0 {
        assert!(asked < 100_000.0, "受信バッファが満杯にならない");
        for _ in 0..200 {
            client.query("people", profiles_of(&[&someone]));
            asked += 1.0;
        }
    }
    assert_eq!(read_metrics(&relay).sum(NOTICES), asked);
}
