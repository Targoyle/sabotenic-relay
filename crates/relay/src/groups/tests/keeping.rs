use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};

use sabotenic_proto::signing::SigningKey;
use sabotenic_proto::{Event, Filter, KIND_VANISH, Pubkey, hex};
use sabotenic_store::{Progress, Store, StoreOptions, WriteItem, WriteOutcome};

use super::simulation::{NOW, tag};
use crate::clock::Clock;
use crate::config::{Creators, Groups};
use crate::flow::{EventBudget, LiveEvent, WriterTask};
use crate::groups::*;
use crate::memory::MemoryTotal;
use crate::publisher::{Publisher, PublisherParts, PublisherThread};
use crate::test_support::{TemporaryDir, temporary_dir};

const MAP_SIZE: usize = 8 << 20;
const BUDGET: usize = 4096;
const GROUP: &str = "a";

struct Bench {
    store: Store,
    live: Arc<LiveGroups>,
    keeper: GroupKeeper,
    thread: PublisherThread,
    written: Receiver<WriterTask>,
    _publisher: Publisher,
    sent: u64,
    _dir: TemporaryDir,
}

fn key(seed: u64) -> SigningKey {
    SigningKey::from_seed(seed)
}

fn pubkey(seed: u64) -> Pubkey {
    key(seed).pubkey()
}

fn restored(store: &Store) -> Registry {
    let settings = Groups {
        creators: Creators::Anyone,
        ..Groups::default()
    };
    Registry::restored_from(store, settings, pubkey(1), [], NOW).unwrap()
}

fn content(registry: &Registry) -> Vec<(String, Group)> {
    let groups = registry.groups().map(|(id, group)| {
        let group = Group {
            published_at: 0,
            ..group.clone()
        };
        (id.to_string(), group)
    });
    groups.collect()
}

impl Bench {
    fn new(reserved_size: usize) -> Self {
        let dir = temporary_dir();
        let options = StoreOptions {
            reserved_size,
            ..StoreOptions::new(MAP_SIZE)
        };
        let store = Store::open(dir.path(), &options).unwrap();
        let (writer, written) = channel();
        let (publisher, thread) = Publisher::new(PublisherParts {
            key: key(1),
            store: store.clone(),
            clock: Clock::of_system(),
            event_budget: EventBudget::new(1 << 20),
            send_memory: MemoryTotal::default(),
            writer,
        });
        let live = Arc::new(LiveGroups::new(restored(&store)));
        let states = publisher.for_states();
        let keeper = GroupKeeper::new(Arc::clone(&live), key(1), states, MemoryTotal::default());
        Self {
            store,
            live,
            keeper,
            thread,
            written,
            _publisher: publisher,
            sent: 0,
            _dir: dir,
        }
    }

    fn event(&mut self, seed: u64, kind: u16, tags: &[&[&str]]) -> Event {
        self.sent += 1;
        let all = std::iter::once(tag(&["h", GROUP])).chain(tags.iter().map(|values| tag(values)));
        key(seed).sign_event(NOW, kind, all.collect(), self.sent.to_string())
    }

    fn write(&mut self, event: &Event) -> (Result<WriteOutcome, GroupRefusal>, Vec<LiveEvent>) {
        let mut json = Vec::new();
        event.write_json(&mut json);
        let item = match event.kind {
            KIND_VANISH => WriteItem::vanish_request(event, &json),
            _ => WriteItem::event(event, &json),
        };
        let judged = self
            .store
            .write_judged_batch([item], NOW, BUDGET, self.keeper.at(NOW))
            .unwrap();
        (judged.outcomes[0], self.keeper.settle())
    }

    fn send(&mut self, seed: u64, kind: u16, tags: &[&[&str]]) -> Vec<LiveEvent> {
        let event = self.event(seed, kind, tags);
        let (outcome, additions) = self.write(&event);
        assert_eq!(outcome, Ok(WriteOutcome::Stored), "{kind}");
        additions
    }

    fn count(&self, filter: Filter) -> u64 {
        self.store.count_all(vec![filter], NOW).unwrap()
    }
}

#[test]
fn どの操作の直後に停止しても_保存した記録から同じ状態に戻る() {
    let mut bench = Bench::new(MAP_SIZE / 4);
    let [admin, member, guest] = [2, 3, 4].map(|seed| hex::encode(&pubkey(seed)));
    let steps: [(u64, u16, &[&[&str]]); 12] = [
        (2, KIND_CREATE_GROUP, &[]),
        (2, KIND_EDIT_METADATA, &[&["name", "x"], &["closed"]]),
        (2, KIND_CREATE_INVITE, &[&["code", "pizza"]]),
        (3, KIND_JOIN_REQUEST, &[&["code", "pizza"]]),
        (2, KIND_PUT_USER, &[&["p", &member, "admin"]]),
        (3, KIND_PUT_USER, &[&["p", &guest]]),
        (3, KIND_UPDATE_PINS, &[&["e", &admin]]),
        (4, 9, &[]),
        (4, KIND_LEAVE_REQUEST, &[]),
        (3, KIND_REMOVE_USER, &[&["p", &admin]]),
        (3, KIND_VANISH, &[]),
        (4, KIND_JOIN_REQUEST, &[&["code", "pizza"]]),
    ];
    for (seed, kind, tags) in steps {
        let additions = bench.send(seed, kind, tags);
        let changes_members = matches!(
            kind,
            KIND_CREATE_GROUP
                | KIND_PUT_USER
                | KIND_REMOVE_USER
                | KIND_JOIN_REQUEST
                | KIND_LEAVE_REQUEST
        );
        assert_eq!(additions.len(), usize::from(changes_members), "{kind}");
        for addition in additions {
            assert_eq!(addition.event.pubkey, pubkey(1));
            assert!(bench.store.contains(&addition.event.id).unwrap());
        }
        let settled = content(&bench.live.settled());
        assert_eq!(content(&restored(&bench.store)), settled, "{kind}");
    }
    let group = bench.live.settled().group(GROUP).unwrap().clone();
    assert!(group.members().keys().eq([&pubkey(4)]));
    assert_eq!(group.pins().len(), 1);
}

#[test]
fn グループの規則が無効の間に受け付けた消去依頼も_起動時に台帳へ反映する() {
    let mut bench = Bench::new(MAP_SIZE / 4);
    let [vanished, returned] = [3, 4].map(|seed| hex::encode(&pubkey(seed)));
    bench.send(2, KIND_CREATE_GROUP, &[]);
    bench.send(2, KIND_PUT_USER, &[&["p", &vanished, "admin"]]);
    bench.send(3, KIND_CREATE_INVITE, &[&["code", "pizza"]]);
    bench.send(2, KIND_PUT_USER, &[&["p", &returned]]);
    for (seed, created_at) in [(3, NOW), (4, NOW - 1)] {
        let tags = vec![tag(&["relay", "ALL_RELAYS"])];
        let request = key(seed).sign_event(created_at, KIND_VANISH, tags, "");
        let mut json = Vec::new();
        request.write_json(&mut json);
        let item = WriteItem::vanish_request(&request, &json);
        let written = bench.store.write_batch([item], NOW, BUDGET).unwrap();
        assert_eq!(written.outcomes, [WriteOutcome::Stored]);
    }
    let is_recorded = |seed: u64| {
        let snapshot = bench.store.snapshot().unwrap();
        let pubkey = pubkey(seed);
        let includes = |bytes: &[u8]| bytes.windows(32).any(|part| part == pubkey);
        let mut rows = snapshot.ledger().unwrap().map(Result::unwrap);
        rows.any(|row| includes(row.name) || includes(row.value))
    };
    assert_eq!([2, 3, 4].map(is_recorded), [true, true, true]);
    let registry = restored(&bench.store);
    let group = registry.group(GROUP).unwrap();
    assert!(!group.is_member(&pubkey(3)) && group.is_member(&pubkey(4)));
    assert!(group.invites.is_empty());
    assert_eq!([2, 3, 4].map(is_recorded), [true, false, true]);
    assert_eq!(content(&restored(&bench.store)), content(&registry));
}

#[test]
fn 保存できなければ_状態も変わらず_何も発行しない() {
    let mut bench = Bench::new(MAP_SIZE - 4096);
    let founding = bench.event(2, KIND_CREATE_GROUP, &[]);
    let (outcome, additions) = bench.write(&founding);
    assert_eq!(outcome, Ok(WriteOutcome::Full));
    assert!(additions.is_empty());
    assert_eq!(bench.live.settled().count(), 0);
    assert_eq!(restored(&bench.store).count(), 0);
    drop(bench.keeper);
    bench.thread.run();
    assert_eq!(bench.written.try_iter().count(), 0);
}

#[test]
fn 重複した管理イベントは_状態を変えない() {
    let mut bench = Bench::new(MAP_SIZE / 4);
    bench.send(2, KIND_CREATE_GROUP, &[]);
    let member = hex::encode(&pubkey(3));
    let addition = bench.event(2, KIND_PUT_USER, &[&["p", &member]]);
    assert_eq!(bench.write(&addition).0, Ok(WriteOutcome::Stored));
    bench.send(2, KIND_REMOVE_USER, &[&["p", &member]]);
    assert_eq!(bench.write(&addition).0, Ok(WriteOutcome::Duplicate));
    let settled = bench.live.settled();
    assert!(!settled.group(GROUP).unwrap().is_member(&pubkey(3)));
    assert_eq!(content(&restored(&bench.store)), content(&settled));
}

#[test]
fn グループの削除を途中で止めても_続きから消し_終わるまで同じ_id_を使わせない() {
    let mut bench = Bench::new(MAP_SIZE / 4);
    bench.send(2, KIND_CREATE_GROUP, &[]);
    for _ in 0..5 {
        bench.send(2, 9, &[]);
    }
    bench.send(2, KIND_DELETE_GROUP, &[]);
    let mut steps = 0;
    while bench.keeper.is_removing() {
        let restored = restored(&bench.store);
        assert_eq!(restored.count(), 0);
        assert_eq!(restored.groups_being_removed().count(), 1, "{steps}");
        let again = bench.event(2, KIND_CREATE_GROUP, &[]);
        assert_eq!(bench.write(&again).0, Err(GroupRefusal::GroupBeingRemoved));
        let progress = bench.keeper.remove_some(&bench.store, 2).unwrap();
        assert_eq!(progress == Progress::Done, !bench.keeper.is_removing());
        steps += 1;
    }
    assert!(steps > 3, "{steps}");
    assert_eq!(restored(&bench.store).groups_being_removed().count(), 0);
    assert_eq!(bench.count(Filter::default()), 1);
    bench.send(2, KIND_CREATE_GROUP, &[]);
    assert_eq!(content(&restored(&bench.store)).len(), 1);
}

#[test]
fn 存在しないグループの状態と_現在より新しい時刻の状態は保存しない() {
    let mut bench = Bench::new(MAP_SIZE / 4);
    let state = |created_at| {
        let tags = vec![tag(&["d", GROUP])];
        key(1).sign_event(created_at, KIND_GROUP_METADATA, tags, "")
    };
    let refused = Err(GroupRefusal::UnknownGroup);
    assert_eq!(bench.write(&state(NOW)).0, refused);
    bench.send(2, KIND_CREATE_GROUP, &[]);
    assert_eq!(bench.write(&state(NOW)).0, Ok(WriteOutcome::Stored));
    assert_eq!(bench.write(&state(NOW + 1)).0, refused);
    let forged = key(2).sign_event(NOW, KIND_GROUP_METADATA, vec![tag(&["d", GROUP])], "");
    assert_eq!(bench.write(&forged).0, Err(GroupRefusal::StateEvent));
}

#[test]
fn 起動時は_発行できていなかった状態だけを発行する() {
    let mut bench = Bench::new(MAP_SIZE / 4);
    bench.send(2, KIND_CREATE_GROUP, &[]);
    for renewed in [5, 0] {
        let live = Arc::new(LiveGroups::new(restored(&bench.store)));
        let (writer, written) = channel();
        let (publisher, thread) = Publisher::new(PublisherParts {
            key: key(1),
            store: bench.store.clone(),
            clock: Clock::of_system(),
            event_budget: EventBudget::new(1 << 20),
            send_memory: MemoryTotal::default(),
            writer,
        });
        let total = MemoryTotal::default();
        let keeper = GroupKeeper::new(live, key(1), publisher.for_states(), total);
        bench.keeper = keeper.having_published_all_states(NOW);
        let sender = std::thread::spawn(move || thread.run());
        let first = written.recv_timeout(std::time::Duration::from_millis(500));
        let mut states: Vec<_> = first.into_iter().collect();
        while states.len() < renewed {
            states.push(written.recv().unwrap());
        }
        assert_eq!(states.len(), renewed);
        for state in &states {
            let outcome = bench.write(&state.live.event).0;
            assert_eq!(outcome, Ok(WriteOutcome::Stored));
        }
        drop(publisher);
        sender.join().unwrap();
    }
}
