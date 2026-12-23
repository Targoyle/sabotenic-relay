use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};

use sabotenic_proto::signing::SigningKey;
use sabotenic_proto::{Event, Filter, KIND_VANISH, Pubkey, hex};
use sabotenic_store::{
    GroupRules, LedgerEntry, Progress, Store, StoreOptions, WriteItem, WriteOutcome,
};
use serde_json::{Value, json};

use super::simulation::{NOW, tag};
use crate::clock::Clock;
use crate::config::{Creators, Groups};
use crate::flow::{EventBudget, LiveEvent, WriterTask};
use crate::groups::ledger::{
    BASICS, DELETION, GROUP_TAG, INVITE, MEMBER, NEWEST_EVENT, PINS, PUBLISHED_AT, REMOVED,
};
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
    publisher: Publisher,
    now: u64,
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
    try_restoring(store).unwrap()
}

fn try_restoring(store: &Store) -> Result<Registry, RestoreError> {
    let settings = Groups {
        creators: Creators::Anyone,
        ..Groups::default()
    };
    Registry::restored_from(store, settings, pubkey(1), [], NOW)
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
            publisher,
            now: NOW,
            sent: 0,
            _dir: dir,
        }
    }

    fn event(&mut self, seed: u64, kind: u16, tags: &[&[&str]]) -> Event {
        self.sent += 1;
        let all = std::iter::once(tag(&["h", GROUP])).chain(tags.iter().map(|values| tag(values)));
        key(seed).sign_event(self.now, kind, all.collect(), self.sent.to_string())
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
            .write_judged_batch([item], self.now, BUDGET, self.keeper.at(self.now))
            .unwrap();
        (judged.outcomes[0], self.keeper.settle())
    }

    fn send(&mut self, seed: u64, kind: u16, tags: &[&[&str]]) -> Vec<LiveEvent> {
        let event = self.event(seed, kind, tags);
        let (outcome, additions) = self.write(&event);
        assert_eq!(outcome, Ok(WriteOutcome::Stored), "{kind}");
        additions
    }

    fn restart(&mut self) {
        self.live = Arc::new(LiveGroups::new(restored(&self.store)));
        let (live, states) = (Arc::clone(&self.live), self.publisher.for_states());
        self.keeper = GroupKeeper::new(live, key(1), states, MemoryTotal::default());
    }

    fn remove_some_and_restart(&mut self, restarts: usize) {
        assert!(restarts < 100, "片付けが終わらない");
        for _ in 0..=restarts {
            self.keeper.remove_some(&self.store, 1).unwrap();
        }
        self.store.clean_up(NOW, BUDGET).unwrap();
        self.restart();
    }

    fn finish_removal(&mut self) {
        while self.keeper.is_removing() {
            self.keeper.remove_some(&self.store, BUDGET).unwrap();
        }
    }

    fn is_open_to_all(&self, event: &Event) -> bool {
        let group = (GROUP_TAG, GROUP.as_bytes());
        self.live
            .can_read(&[pubkey(7)], event.kind, &event.pubkey, group)
    }

    fn put_row(&self, name: Vec<u8>, value: Option<Vec<u8>>) {
        let topic = (GROUP_TAG, GROUP.as_bytes().to_vec());
        let row = LedgerEntry { topic, name, value };
        self.store.write_ledger(&[row]).unwrap();
    }

    fn row(&self, wanted: u8) -> (Vec<u8>, Vec<u8>) {
        let snapshot = self.store.snapshot().unwrap();
        let mut rows = snapshot.ledger().unwrap().map(Result::unwrap);
        let row = rows.find(|row| row.name[0] == wanted).unwrap();
        (row.name.to_vec(), row.value.to_vec())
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
    drop((bench.keeper, bench.publisher));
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
    bench.now += 1;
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
            let WriterTask::Store(state) = state else {
                panic!("状態の保存を依頼するはず: {state:?}");
            };
            let outcome = bench.write(&state.live.event).0;
            assert_eq!(outcome, Ok(WriteOutcome::Stored));
        }
        drop(publisher);
        sender.join().unwrap();
    }
}

#[test]
fn 削除したグループの管理イベントは_再送しても受け付けず_作り直したグループにも適用しない() {
    let mut bench = Bench::new(MAP_SIZE / 4);
    let member = hex::encode(&pubkey(3));
    let founding = bench.event(2, KIND_CREATE_GROUP, &[]);
    let promotion = bench.event(2, KIND_PUT_USER, &[&["p", &member, "admin"]]);
    let post = bench.event(3, 9, &[]);
    bench.now = NOW + 100;
    let ahead_of_clock = bench.event(2, KIND_DELETE_EVENT, &[&["e", &hex::encode(&post.id)]]);
    bench.now = NOW;
    for event in [&founding, &promotion, &post, &ahead_of_clock] {
        assert_eq!(bench.write(event).0, Ok(WriteOutcome::Stored));
    }
    bench.send(3, KIND_REMOVE_USER, &[&["p", &member]]);
    bench.send(2, KIND_DELETE_GROUP, &[]);
    bench.finish_removal();
    let request = {
        let tags = vec![tag(&["relay", "ALL_RELAYS"])];
        key(2).sign_event(NOW, KIND_VANISH, tags, "")
    };
    assert_eq!(bench.write(&request).0, Ok(WriteOutcome::Stored));
    bench.store.clean_up(NOW, BUDGET).unwrap();
    bench.now = NOW + 100;
    let at_last_event = bench.event(4, KIND_CREATE_GROUP, &[]);
    for restarts in [false, true] {
        if restarts {
            bench.restart();
        }
        for event in [&founding, &at_last_event] {
            assert_eq!(bench.write(event).0, Err(GroupRefusal::OlderThanDeletion));
        }
        assert_eq!(bench.write(&promotion).0, Err(GroupRefusal::UnknownGroup));
    }

    bench.now = NOW + 101;
    bench.send(4, KIND_CREATE_GROUP, &[]);
    bench.send(
        4,
        KIND_PUT_USER,
        &[&["p", &hex::encode(&pubkey(2)), "admin"]],
    );
    for restarts in [false, true] {
        if restarts {
            bench.restart();
        }
        for event in [&promotion, &ahead_of_clock] {
            assert_eq!(bench.write(event).0, Err(GroupRefusal::OlderThanGroup));
        }
        let settled = bench.live.settled();
        assert!(!settled.group(GROUP).unwrap().is_member(&pubkey(3)));
        assert_eq!(content(&restored(&bench.store)), content(&settled));
    }
}

#[test]
fn 削除したグループの投稿は_削除の途中でも終わった後でも_全員に公開しない() {
    let mut bench = Bench::new(MAP_SIZE / 4);
    bench.send(2, KIND_CREATE_GROUP, &[]);
    bench.send(2, KIND_EDIT_METADATA, &[&["private"], &["hidden"]]);
    let post = bench.event(2, 9, &[]);
    assert_eq!(bench.write(&post).0, Ok(WriteOutcome::Stored));
    assert!(!bench.is_open_to_all(&post));
    bench.send(2, KIND_DELETE_GROUP, &[]);
    assert!(!bench.is_open_to_all(&post));
    bench.finish_removal();
    for restarts in [false, true] {
        if restarts {
            bench.restart();
        }
        assert!(!bench.is_open_to_all(&post), "{restarts}");
    }
}

#[test]
fn 片付けの途中で停止しても_時刻が先の以前の投稿は_作り直したグループへ再送できない() {
    let mut bench = Bench::new(MAP_SIZE / 4);
    bench.send(2, KIND_CREATE_GROUP, &[]);
    bench.send(2, KIND_EDIT_METADATA, &[&["private"]]);
    let now_and_ahead: Vec<_> = [0, 600]
        .into_iter()
        .flat_map(|lead| [9, 5, 9, 30_000, 9].map(|kind| (lead, kind)))
        .map(|(lead, kind)| {
            bench.now = NOW + lead;
            bench.event(2, kind, &[&["d", "x"]])
        })
        .collect();
    bench.now = NOW;
    for event in &now_and_ahead {
        assert!(bench.write(event).0.unwrap().is_stored(), "{}", event.kind);
    }
    bench.send(2, KIND_DELETE_GROUP, &[]);
    let mut restarts = 0;
    while bench.keeper.is_removing() {
        bench.remove_some_and_restart(restarts);
        restarts += 1;
        for event in &now_and_ahead {
            let refused = bench.write(event).0;
            assert_eq!(refused, Err(GroupRefusal::UnknownGroup));
        }
    }
    assert!(restarts > 3, "{restarts}");
    bench.now = NOW + 1;
    bench.send(4, KIND_CREATE_GROUP, &[]);
    for event in &now_and_ahead {
        let expected = match event.created_at > NOW {
            true => Ok(WriteOutcome::Deleted),
            false => Err(GroupRefusal::OlderThanGroup),
        };
        assert_eq!(bench.write(event).0, expected, "{}", event.kind);
    }
    bench.now = NOW + 700;
    bench.send(4, 30_000, &[&["d", "x"]]);
    bench.send(2, 30_000, &[&["d", "x"]]);
}

#[test]
fn 時刻が先のイベントでメンバーになった人も_消去依頼でグループから外れる() {
    let mut bench = Bench::new(MAP_SIZE / 4);
    bench.now = NOW + 500;
    let founding = bench.event(2, KIND_CREATE_GROUP, &[]);
    let addition = bench.event(2, KIND_PUT_USER, &[&["p", &hex::encode(&pubkey(3))]]);
    let request_to_join = bench.event(4, KIND_JOIN_REQUEST, &[]);
    bench.now = NOW;
    for event in [&founding, &addition, &request_to_join] {
        assert_eq!(bench.write(event).0, Ok(WriteOutcome::Stored));
    }
    bench.now = NOW + 10;
    for seed in [2, 3, 4] {
        let tags = vec![tag(&["relay", "ALL_RELAYS"])];
        let request = key(seed).sign_event(bench.now, KIND_VANISH, tags, "");
        assert_eq!(bench.write(&request).0, Ok(WriteOutcome::Stored));
        for registry in [&*bench.live.settled(), &restored(&bench.store)] {
            let group = registry.group(GROUP).unwrap();
            assert!(!group.is_member(&pubkey(seed)), "{seed}");
        }
    }
}

#[test]
fn グループを削除すると_以前の鍵で署名した状態イベントも消す() {
    let mut bench = Bench::new(MAP_SIZE / 4);
    bench.send(2, KIND_CREATE_GROUP, &[]);
    let former_key = key(8);
    let others = [(KIND_GROUP_METADATA, "other"), (30_000, GROUP)];
    let states = STATE_KINDS.map(|kind| (kind, GROUP));
    for (kind, identifier) in states.chain(others) {
        let event = former_key.sign_event(NOW, kind, vec![tag(&["d", identifier])], "");
        let mut json = Vec::new();
        event.write_json(&mut json);
        let item = WriteItem::event(&event, &json);
        let written = bench.store.write_batch([item], NOW, BUDGET).unwrap();
        assert!(written.outcomes[0].is_stored());
    }
    let by_former_key = Filter {
        authors: Some(vec![former_key.pubkey()]),
        ..Filter::default()
    };
    bench.send(2, KIND_DELETE_GROUP, &[]);
    let mut restarts = 0;
    while bench.keeper.is_removing() {
        bench.remove_some_and_restart(restarts);
        restarts += 1;
    }
    assert_eq!(bench.count(by_former_key), 2);
}

#[test]
fn 古くなった削除の記録は_台帳からも消す() {
    let mut bench = Bench::new(MAP_SIZE / 4);
    bench.send(2, KIND_CREATE_GROUP, &[]);
    bench.send(2, KIND_DELETE_GROUP, &[]);
    bench.finish_removal();
    let count = |bench: &Bench| bench.store.snapshot().unwrap().ledger().unwrap().count();
    for (now, expected) in [(NOW + 3600, 1), (NOW + 3601, 0)] {
        bench
            .keeper
            .forget_old_deletions(&bench.store, now)
            .unwrap();
        assert_eq!(count(&bench), expected);
        assert_eq!(bench.live.settled().deletions.len(), expected);
    }
}

fn private_group() -> Bench {
    let mut bench = Bench::new(MAP_SIZE / 4);
    let member = hex::encode(&pubkey(3));
    bench.send(2, KIND_CREATE_GROUP, &[]);
    bench.send(2, KIND_PUT_USER, &[&["p", &member]]);
    bench.send(2, KIND_CREATE_INVITE, &[&["code", "pizza"]]);
    bench.send(2, KIND_UPDATE_PINS, &[&["e", &member]]);
    bench.send(2, KIND_EDIT_METADATA, &[&["private"]]);
    bench
}

fn is_ledger_error(result: Result<Registry, RestoreError>) -> bool {
    matches!(result, Err(RestoreError::Ledger(_)))
}

#[test]
fn 台帳に読めない行か_欠けた行があれば_復元を中止する() {
    let bench = private_group();
    assert!(try_restoring(&bench.store).is_ok());
    for item in [MEMBER, INVITE, PINS, PUBLISHED_AT, BASICS, NEWEST_EVENT] {
        let (name, value) = bench.row(item);
        let cut = value[..value.len() - 1].to_vec();
        for broken in [vec![], b"broken".to_vec(), cut] {
            bench.put_row(name.clone(), Some(broken));
            assert!(is_ledger_error(try_restoring(&bench.store)), "{item}");
        }
        bench.put_row(name.clone(), Some(value.clone()));
        let longer = [&name[..], b"x"].concat();
        bench.put_row(longer.clone(), Some(value.clone()));
        assert!(is_ledger_error(try_restoring(&bench.store)), "{item}");
        bench.put_row(longer, None);
        if [PUBLISHED_AT, BASICS, NEWEST_EVENT].contains(&item) {
            bench.put_row(name.clone(), None);
            assert!(is_ledger_error(try_restoring(&bench.store)), "{item}");
            bench.put_row(name, Some(value));
        }
        assert!(try_restoring(&bench.store).is_ok(), "{item}");
    }
    for (name, value) in [
        (vec![], vec![]),
        (vec![200], vec![]),
        (vec![REMOVED], vec![0xff]),
        (vec![REMOVED], GROUP.as_bytes().to_vec()),
        (vec![DELETION], vec![0; 7]),
    ] {
        bench.put_row(name.clone(), Some(value));
        assert!(is_ledger_error(try_restoring(&bench.store)), "{name:?}");
        bench.put_row(name, None);
    }
    assert!(try_restoring(&bench.store).is_ok());
}

#[test]
fn 基本の情報に知らない項目があっても_省略できる項目が欠けても読め_必須の項目が欠ければ中止する() {
    let bench = private_group();
    let original = content(&restored(&bench.store));
    let (name, value) = bench.row(BASICS);
    let basics: Value = serde_json::from_slice(&value).unwrap();
    let restore_with = |edit: &dyn Fn(&mut Value)| {
        let mut basics = basics.clone();
        edit(&mut basics);
        bench.put_row(name.clone(), Some(basics.to_string().into_bytes()));
        try_restoring(&bench.store)
    };
    let without = |path: &str, item: &str| {
        restore_with(&|basics| {
            let object = basics.pointer_mut(path).unwrap().as_object_mut().unwrap();
            assert!(object.remove(item).is_some(), "{item}");
        })
    };
    let extended = restore_with(&|basics| {
        basics["later"] = json!({"x": 1});
        basics["metadata"]["later"] = json!([1]);
    });
    assert_eq!(content(&extended.unwrap()), original);
    let optional = [("", "parent"), ("", "children")].into_iter().chain(
        ["name", "picture", "banner", "about", "supported_kinds"].map(|item| ("/metadata", item)),
    );
    for (path, item) in optional {
        assert_eq!(content(&without(path, item).unwrap()), original, "{item}");
    }
    let required = [("", "id"), ("", "metadata"), ("", "founded_at")]
        .into_iter()
        .chain(
            ["is_private", "is_restricted", "is_hidden", "is_closed"]
                .map(|item| ("/metadata", item)),
        );
    for (path, item) in required {
        assert!(is_ledger_error(without(path, item)), "{item}");
    }
}

#[test]
fn 無効にして起動するときは_閲覧を制限したグループか招待コードが残っていれば中止する() {
    for (flags, is_guarded) in [
        (&[][..], false),
        (&[&["restricted"][..], &["closed"]], false),
        (&[&["private"]], true),
        (&[&["hidden"]], true),
    ] {
        let mut bench = Bench::new(MAP_SIZE / 4);
        let refuses = |bench: &Bench| match refuse_to_expose_groups(&bench.store, NOW) {
            Err(RestoreError::WouldExpose) => true,
            other => other.map(|()| false).unwrap(),
        };
        assert!(!refuses(&bench));
        bench.send(2, KIND_CREATE_GROUP, &[]);
        bench.send(2, KIND_EDIT_METADATA, flags);
        assert_eq!(refuses(&bench), is_guarded, "{flags:?}");
        bench.send(2, KIND_DELETE_GROUP, &[]);
        assert_eq!(refuses(&bench), is_guarded, "{flags:?}");
        bench.finish_removal();
        assert!(!refuses(&bench), "{flags:?}");
    }
    let mut bench = Bench::new(MAP_SIZE / 4);
    bench.send(2, KIND_CREATE_GROUP, &[]);
    bench.send(2, KIND_EDIT_METADATA, &[&["closed"]]);
    let invite = bench.event(2, KIND_CREATE_INVITE, &[&["code", "pizza"]]);
    assert_eq!(bench.write(&invite).0, Ok(WriteOutcome::Stored));
    let refused = refuse_to_expose_groups(&bench.store, NOW);
    assert!(matches!(refused, Err(RestoreError::WouldExpose)));
    bench.send(2, KIND_DELETE_EVENT, &[&["e", &hex::encode(&invite.id)]]);
    refuse_to_expose_groups(&bench.store, NOW).unwrap();
    bench.send(2, KIND_CREATE_INVITE, &[&["code", "pasta"]]);
    bench.send(2, KIND_DELETE_GROUP, &[]);
    let refused = refuse_to_expose_groups(&bench.store, NOW);
    assert!(matches!(refused, Err(RestoreError::WouldExpose)));
    bench.finish_removal();
    refuse_to_expose_groups(&bench.store, NOW).unwrap();
    let bench = private_group();
    bench.put_row(vec![BASICS], Some(b"broken".to_vec()));
    let refused = refuse_to_expose_groups(&bench.store, NOW);
    assert!(matches!(refused, Err(RestoreError::Ledger(_))));
}

#[test]
fn リレーが署名した状態だけがあり_台帳に無いグループがあれば_復元を中止する() {
    for (signer, is_refused) in [(1, true), (2, false)] {
        let bench = Bench::new(MAP_SIZE / 4);
        let state = key(signer).sign_event(NOW, KIND_GROUP_METADATA, vec![tag(&["d", GROUP])], "");
        let mut json = Vec::new();
        state.write_json(&mut json);
        let item = WriteItem::event(&state, &json);
        let written = bench.store.write_batch([item], NOW, BUDGET).unwrap();
        assert!(written.outcomes[0].is_stored());
        let restored = try_restoring(&bench.store);
        let is_unknown = |id: &str| id == GROUP;
        let refused = matches!(&restored, Err(RestoreError::NotInLedger(id)) if is_unknown(id));
        assert_eq!(refused, is_refused);
        assert_eq!(restored.is_err(), is_refused);
    }
}
