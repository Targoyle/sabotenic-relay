mod common;

use common::*;
use sabotenic_proto::{Event, EventView, Filter, KIND_VANISH};
use sabotenic_store::WriteOutcome::*;
use sabotenic_store::{
    Addition, Consequences, Fate, Judge, LedgerEntry, Progress, Removal, Store, StoreError,
    StoreOptions, Stored, TagSweep, WriteItem, WriteOutcome, writing_cost,
};

const TOPIC: u8 = b'h';
const REFUSED: u16 = 666;
const RECORDED: u16 = 9000;

#[derive(Debug, Default)]
struct Notebook {
    additions: Vec<Event>,
    removals: Vec<Removal>,
    seen_before: Vec<bool>,
    seen_by_prefix: Vec<bool>,
    judged: Vec<u8>,
    stored: Vec<Consequences>,
    restarts: usize,
    commits: usize,
}

impl Judge for Notebook {
    type Refusal = &'static str;

    fn start_over(&mut self) {
        self.judged.clear();
        self.stored.clear();
        self.seen_before.clear();
        self.seen_by_prefix.clear();
        self.restarts += 1;
    }

    fn judge(
        &mut self,
        item: WriteItem<'_>,
        stored: &Stored<'_, '_>,
    ) -> Result<Consequences, &'static str> {
        let event = item.event_to_store();
        self.judged.push(event.id[0]);
        let previous = stored.event(&id(event.id[0] - 1)).unwrap();
        self.seen_before.push(previous.is_some());
        let prefix = [event.id[0] - 1; 4];
        let mut found = stored.events_with_id_prefix(&prefix).unwrap();
        self.seen_by_prefix.push(found.next().is_some());
        if event.kind == REFUSED {
            return Err("refused");
        }
        if event.kind != RECORDED && !item.asks_to_vanish() {
            return Ok(Consequences::default());
        }
        let topic = event.tag_value("h").unwrap_or("a").as_bytes().to_vec();
        Ok(Consequences {
            entries: vec![LedgerEntry {
                topic: (TOPIC, topic),
                name: match event.tag_value("name") {
                    Some(name) => name.as_bytes().to_vec(),
                    None => event.id[0].to_string().into_bytes(),
                },
                value: match event.tag_value("forget") {
                    Some(_) => None,
                    None => Some(vec![event.id[0]]),
                },
            }],
            additions: self
                .additions
                .iter()
                .map(|event| Addition {
                    event: event.clone(),
                    json: json(event),
                })
                .collect(),
            removals: self.removals.clone(),
        })
    }

    fn note_stored(&mut self, consequences: Consequences) {
        self.stored.push(consequences);
    }

    fn before_commit(&mut self) {
        self.commits += 1;
    }
}

type Outcomes = Vec<Result<WriteOutcome, &'static str>>;

fn try_write(
    store: &Store,
    events: &[Event],
    judge: &mut Notebook,
) -> Result<Outcomes, StoreError> {
    let jsons: Vec<_> = events.iter().map(json).collect();
    let items = events
        .iter()
        .zip(&jsons)
        .map(|(event, json)| match event.kind == KIND_VANISH {
            true => WriteItem::vanish_request(event, json),
            false => WriteItem::event(event, json),
        });
    let judged = store.write_judged_batch(items, NOW, BUDGET, judge)?;
    Ok(judged.outcomes)
}

fn write(t: &TestStore, events: &[Event], judge: &mut Notebook) -> Outcomes {
    try_write(&t.store, events, judge).unwrap()
}

fn ledger(store: &Store) -> Vec<(String, u8)> {
    let snapshot = store.snapshot().unwrap();
    let mut rows: Vec<_> = snapshot
        .ledger()
        .unwrap()
        .map(|row| {
            let row = row.unwrap();
            let name = String::from_utf8(row.name.to_vec()).unwrap();
            (name, row.value[0])
        })
        .collect();
    rows.sort();
    rows
}

fn named_after_events(events: &[u8]) -> Vec<(String, u8)> {
    let rows = events.iter().map(|n| (n.to_string(), *n));
    rows.collect()
}

fn recorded(n: u8, topic: &str) -> Event {
    event(n, 1, RECORDED, 100, &[&["h", topic]])
}

#[test]
fn 使ったコストには_判定に伴って保存した分も含め_拒否したものは_1_と数える() {
    let t = TestStore::new();
    let addition = event(50, 2, 1, 100, &[&["t", "x"], &["t", "y"]]);
    let mut judge = Notebook {
        additions: vec![addition.clone()],
        ..Notebook::default()
    };
    let plain = event(3, 1, 1, 100, &[]);
    let events = [
        recorded(10, "a"),
        event(20, 1, REFUSED, 100, &[]),
        plain.clone(),
        plain.clone(),
    ];
    let jsons: Vec<_> = events.iter().map(json).collect();
    let items = events.iter().zip(jsons.iter().map(Vec::as_slice));
    let judged = t.store.write_judged_batch(items, NOW, BUDGET, &mut judge);
    let judged = judged.unwrap();
    assert_eq!(
        judged.outcomes,
        [Ok(Stored), Err("refused"), Ok(Stored), Ok(Duplicate)]
    );
    let cost_of = |event: &Event| writing_cost(event, &json(event));
    let entry = 1;
    let stored = cost_of(&events[0]) + cost_of(&addition) + entry + cost_of(&plain);
    assert_eq!(judged.spent, stored + 2);
}

#[test]
fn 順に判定し_先に保存した分を見て_拒否したものだけを保存しない() {
    let t = TestStore::new();
    let events = [
        event(1, 1, 1, 100, &[]),
        event(2, 1, REFUSED, 101, &[]),
        event(3, 1, 1, 102, &[]),
        event(4, 1, 1, 103, &[]),
    ];
    let mut judge = Notebook::default();
    let outcomes = write(&t, &events, &mut judge);
    assert_eq!(
        outcomes,
        [Ok(Stored), Err("refused"), Ok(Stored), Ok(Stored)]
    );
    assert_eq!(judge.judged, [1, 2, 3, 4]);
    assert_eq!(judge.seen_before, [false, true, false, true]);
    assert_eq!((judge.stored.len(), judge.commits), (3, 1));
    assert_eq!(t.all(), [id(4), id(3), id(1)]);
    t.verify();
}

#[test]
fn 保存しなかったイベントの結果は_記録も通知もしない() {
    let t = TestStore::new();
    let mut judge = Notebook {
        additions: vec![event(20, 9, 1, 100, &[])],
        ..Notebook::default()
    };
    let first = [recorded(1, "a")];
    assert_eq!(write(&t, &first, &mut judge), [Ok(Stored)]);
    assert_eq!(judge.stored.len(), 1);
    assert_eq!(write(&t, &first, &mut judge), [Ok(Duplicate)]);
    assert!(judge.stored.is_empty());
    assert_eq!(ledger(&t.store), named_after_events(&[1]));
    assert_eq!(t.all(), [id(1), id(20)]);
}

#[test]
fn 台帳は再起動しても残り_話題ごとに少しずつ消せる() {
    let t = TestStore::new();
    let mut judge = Notebook::default();
    let events: Vec<_> = (1..=9)
        .map(|n| recorded(n, ["a", "b", "c"][usize::from(n % 3)]))
        .collect();
    write(&t, &events, &mut judge);
    let t = t.reopen();
    let after = |events: &[u8]| assert_eq!(ledger(&t.store), named_after_events(events));
    after(&[1, 2, 3, 4, 5, 6, 7, 8, 9]);
    let topic = (TOPIC, &b"b"[..]);
    assert_eq!(t.store.forget_ledger(topic, 2).unwrap(), Progress::More);
    after(&[2, 3, 5, 6, 7, 8, 9]);
    assert_eq!(t.store.forget_ledger(topic, 2).unwrap(), Progress::Done);
    assert_eq!(t.store.forget_ledger(topic, 2).unwrap(), Progress::Done);
    after(&[2, 3, 5, 6, 8, 9]);
    let topic = (TOPIC, &b"a"[..]);
    assert_eq!(t.store.forget_ledger(topic, 3).unwrap(), Progress::Done);
    after(&[2, 5, 8]);
    assert_eq!(t.all().len(), 9);
    t.verify();
}

#[test]
fn 台帳は項目ごとに最新の値だけを持ち_消した項目は残さない() {
    let t = TestStore::new();
    let mut judge = Notebook::default();
    let note = |n: u8, name: &str, tags: &[&[&str]]| {
        let name = ["name", name];
        let tags = [&[&["h", "a"][..], &name], tags].concat();
        event(n, 1, RECORDED, 100, &tags)
    };
    let events = [
        note(1, "x", &[]),
        note(2, "y", &[]),
        note(3, "x", &[]),
        note(4, "y", &[&["forget", ""]]),
        note(5, "z", &[&["forget", ""]]),
    ];
    assert!(write(&t, &events, &mut judge).iter().all(Result::is_ok));
    assert_eq!(ledger(&t.store), [("x".to_owned(), 3)]);
    t.verify();
}

#[test]
fn 消去の途中のイベントは_判定では無いものとして扱い_削除もしない() {
    let t = TestStore::new();
    let by_author = event(5, 1, 1, 100, &[&["h", "a"]]);
    let after_request = event(7, 1, 1, 501, &[&["h", "a"]]);
    t.write_many(&[by_author.clone(), after_request]);
    let mut judge = Notebook {
        removals: vec![Removal::Event(by_author.id)],
        ..Notebook::default()
    };
    let events = [
        event(6, 2, 1, 100, &[]),
        event(10, 1, KIND_VANISH, 500, &[&["relay", "ALL_RELAYS"]]),
        event(6, 2, 1, 100, &[]),
        event(8, 2, 1, 100, &[]),
    ];
    write(&t, &events, &mut judge);
    assert_eq!(judge.judged, [6, 10, 6, 8]);
    assert_eq!(judge.seen_before, [true, false, false, true]);
    assert_eq!(judge.seen_by_prefix, judge.seen_before);
    t.clean_all(NOW);
    assert_eq!(t.write(&by_author), Vanished);
    t.verify();
}

#[test]
fn 禁止による消去の途中のイベントも_判定では無いものとして扱う() {
    let t = TestStore::new();
    let banned = event(5, 1, 1, 100, &[&["h", "a"]]);
    t.write_many(&[banned.clone(), event(7, 2, 1, 100, &[&["h", "a"]])]);
    assert!(t.store.erase_author(&banned.pubkey, &[]).unwrap());
    let mut judge = Notebook::default();
    let events = [event(6, 2, 1, 100, &[]), event(8, 2, 1, 100, &[])];
    write(&t, &events, &mut judge);
    assert_eq!(judge.seen_before, [false, true]);
    assert_eq!(judge.seen_by_prefix, judge.seen_before);
    t.clean_all(NOW);
    assert_eq!(t.all(), [id(6), id(7), id(8)]);
    t.verify();
}

#[test]
fn 台帳は_元のイベントを消去で失っても残る() {
    let t = TestStore::new();
    let mut judge = Notebook::default();
    write(&t, &[recorded(1, "a")], &mut judge);
    let request = event(3, 1, KIND_VANISH, 500, &[&["relay", "ALL_RELAYS"]]);
    assert_eq!(write(&t, &[request], &mut judge), [Ok(Stored)]);
    t.clean_all(NOW);
    assert_eq!(t.all(), [id(3)]);
    assert_eq!(ledger(&t.store), named_after_events(&[1, 3]));
    t.verify();
}

#[test]
fn 判定で決まったイベントの追加と削除は_元のイベントと同じ時点で見える() {
    let t = TestStore::new();
    let post = event(10, 2, 1, 50, &[&["h", "a"]]);
    let state = event(11, 7, 39000, 50, &[&["d", "a"]]);
    t.write_many(&[post.clone(), state.clone()]);
    let mut judge = Notebook {
        additions: vec![event(20, 7, 9001, 100, &[&["h", "a"]])],
        removals: vec![
            Removal::Event(post.id),
            Removal::Event(id(99)),
            Removal::Address {
                kind: 39000,
                pubkey: state.pubkey,
                identifier: "a".to_owned(),
            },
        ],
        ..Notebook::default()
    };
    assert_eq!(write(&t, &[recorded(1, "a")], &mut judge), [Ok(Stored)]);
    assert_eq!(t.all(), [id(1), id(20)]);
    assert_eq!(t.write(&post), Deleted);
    assert_eq!(t.write(&state), Stored);
    t.verify();
}

#[test]
fn 追加のイベントを保存できなければ_元のイベントと記録も保存しない() {
    let t = TestStore::new();
    t.write(&event(20, 7, 1, 100, &[]));
    let mut judge = Notebook {
        additions: vec![event(20, 7, 1, 100, &[])],
        ..Notebook::default()
    };
    let events = [event(1, 1, 1, 100, &[]), recorded(2, "a")];
    assert_eq!(write(&t, &events, &mut judge), [Ok(Stored)]);
    let error = try_write(&t.store, &events[1..], &mut judge).unwrap_err();
    assert!(matches!(error, StoreError::Incomplete), "{error}");
    assert!(judge.judged.is_empty() && judge.stored.is_empty());
    assert!(ledger(&t.store).is_empty());
    assert_eq!(t.all(), [id(1), id(20)]);
    t.verify();
}

#[test]
fn 容量が足りなければ_判定をやり直せる状態に戻して_full_を返す() {
    let t = TestStore::with(&StoreOptions {
        reserved_size: MAP_SIZE - 80 * 4096,
        ..options()
    });
    let large = |n: u8| with_many_tags(recorded(n, "a"), 300);
    let mut judge = Notebook {
        additions: vec![with_many_tags(event(200, 9, 1, 100, &[]), 1000)],
        ..Notebook::default()
    };
    let mut stored = 0;
    let refused = (1..100).find(|n| {
        judge.additions[0].id = id(200 - n);
        let outcome = write(&t, &[large(*n)], &mut judge)[0];
        stored += u8::from(outcome == Ok(Stored));
        outcome == Ok(Full)
    });
    let refused = refused.expect("いつか容量が足りなくなる");
    assert!(judge.stored.is_empty(), "{refused}");
    assert_eq!(ledger(&t.store).len(), usize::from(stored));
    assert_eq!(t.all().len(), 2 * usize::from(stored));
    t.verify();
}

fn except_9008(record: &sabotenic_store::Record<'_>) -> Fate {
    match record.kind() {
        9008 => Fate::Kept,
        _ => Fate::Removed,
    }
}

#[test]
fn タグで選んで消したイベントのうち_指定したものは_再送も以前の内容も受け付けない() {
    let t = TestStore::new();
    let tags: &[&[&str]] = &[&["h", "a"], &["d", "x"]];
    let [early, late, request] = [(1, 1, 100), (2, 1, 201), (3, 5, 202)]
        .map(|(n, kind, created_at)| event(n, 1, kind, created_at, tags));
    let [former, latest, newer] =
        [(4, 203), (5, 204), (6, 205)].map(|(n, created_at)| event(n, 1, 30_000, created_at, tags));
    assert_eq!(t.write(&former), Stored);
    assert_eq!(t.write(&latest), Replaced);
    t.write_many(&[early.clone(), late.clone(), request.clone()]);
    let mut sweep = TagSweep::new(TOPIC, b"a");
    let fate_of = |record: &sabotenic_store::Record<'_>| match record.created_at() > 200 {
        true => Fate::RemovedForGood,
        false => Fate::Removed,
    };
    while t.store.discard_tagged(&mut sweep, 1, fate_of).unwrap() == Progress::More {}
    assert!(t.all().is_empty());
    for cleans in [false, true] {
        if cleans {
            t.clean_all(NOW);
        }
        for refused in [&late, &request, &former, &latest] {
            assert_eq!(t.write(refused), Deleted, "{}", refused.id[0]);
        }
    }
    assert_eq!([t.write(&early), t.write(&newer)], [Stored; 2]);
    t.verify();
}

#[test]
fn 作者が削除依頼を削除しようとしても_届いていない依頼を拒否しない() {
    let t = TestStore::new();
    let request = event(1, 1, 5, 100, &[]);
    assert_eq!(
        t.write(&request_for(2, 1, std::slice::from_ref(&request))),
        Stored
    );
    assert_eq!(t.write(&request), Stored);
}

#[test]
fn タグで選んだイベントを_残すものを除いて_少しずつ消せる() {
    let t = TestStore::new();
    let mut events: Vec<_> = (1..=20)
        .map(|n| event(n, 1, 1, u64::from(n), &[&["h", "a"]]))
        .collect();
    events.push(event(30, 1, 9008, 100, &[&["h", "a"]]));
    events.push(event(31, 1, 1, 100, &[&["h", "b"]]));
    t.write_many(&events);
    let mut sweep = TagSweep::new(TOPIC, b"a");
    let mut step = || t.store.discard_tagged(&mut sweep, 8, except_9008).unwrap();
    assert_eq!([step(), step()], [Progress::More; 2]);
    assert_eq!(t.all().len(), 6);
    assert_eq!(step(), Progress::Done);
    assert_eq!(t.query(Filter::default()), [id(30), id(31)]);
    t.clean_all(NOW);
    t.verify();
    assert_eq!(t.entries("events"), 2);
}

#[test]
fn 残すイベントが多くても_1_回に読む件数には上限がある() {
    let t = TestStore::new();
    let kept = (1..=20).map(|n| event(n, 1, 9008, 1000 + u64::from(n), &[&["h", "a"]]));
    let unwanted = (21..=23).map(|n| event(n, 1, 1, u64::from(n), &[&["h", "a"]]));
    t.write_many(&kept.chain(unwanted).collect::<Vec<_>>());
    let mut sweep = TagSweep::new(TOPIC, b"a");
    let mut left = Vec::new();
    loop {
        let progress = t.store.discard_tagged(&mut sweep, 2, except_9008).unwrap();
        left.push(t.all().len());
        if progress == Progress::Done {
            break;
        }
    }
    assert_eq!(left, [23, 23, 21, 20]);
    t.verify();
}

#[test]
fn 指定した_kind_は_作者の削除依頼を受け付けても消さない() {
    let t = TestStore::with(&StoreOptions {
        kinds_kept_by_authors_requests: &[9009],
        ..options()
    });
    let events = [event(1, 1, 9009, 100, &[]), event(2, 1, 1, 100, &[])];
    t.write_many(&events);
    assert_eq!(t.write(&request_for(3, 1, &events)), Stored);
    assert_eq!(t.all(), [id(3), id(1)]);
}
