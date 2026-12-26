mod certificates;
mod fake_relay;
mod fake_source;
mod running;

use std::sync::mpsc::Receiver;
use std::time::Duration;

use sabotenic_proto::signing::SigningKey;
use sabotenic_proto::{Event, Pubkey};

pub use self::certificates::{client_trusting_test_authority, trusted_pem};
pub use self::fake_relay::{FakeRelay, ok};
pub use self::fake_source::{FakeSource, event_message, send};
pub use self::running::{Running, run_to_end, settings};

pub const PATIENCE: Duration = Duration::from_secs(20);

pub fn key(seed: u64) -> SigningKey {
    SigningKey::from_seed(seed)
}

pub fn pubkeys(seeds: impl IntoIterator<Item = u64>) -> Vec<Pubkey> {
    seeds.into_iter().map(|seed| key(seed).pubkey()).collect()
}

pub fn profile(seed: u64, created_at: u64, content: &str) -> Event {
    key(seed).sign_event(created_at, 0, vec![], content)
}

pub fn json_of(event: &Event) -> String {
    let mut json = Vec::new();
    event.write_json(&mut json);
    String::from_utf8(json).unwrap()
}

pub fn sorted(mut pubkeys: Vec<Pubkey>) -> Vec<Pubkey> {
    pubkeys.sort_unstable();
    pubkeys
}

pub fn next<T>(receiver: &Receiver<T>) -> T {
    receiver.recv_timeout(PATIENCE).expect("期限までに届く")
}

pub fn has_nothing_more<T>(receiver: &Receiver<T>) -> bool {
    receiver.try_recv().is_err()
}
