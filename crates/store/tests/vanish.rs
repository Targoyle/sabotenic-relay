mod common;

use std::ops::ControlFlow;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use common::*;
use sabotenic_proto::{Event, EventView, Filter, Id, Pubkey};
use sabotenic_store::WriteOutcome::*;
use sabotenic_store::{
    Cleaned, Completeness, Count, Progress, Query, StoreError, StoreOptions, WriteItem,
};

const OLD_DATABASES: [&str; 12] = [
    "meta",
    "events",
    "deleted",
    "removing",
    "by_id",
    "by_time",
    "by_author",
    "by_author_kind",
    "by_kind",
    "by_tag",
    "by_replaceable",
    "by_expiration",
];

fn request(n: u8, author: u8, created_at: u64) -> Event {
    event(n, author, 62, created_at, &[&["relay", "ALL_RELAYS"]])
}

fn accept(t: &TestStore, request: &Event, budget: usize) -> Cleaned {
    let (outcome, cleaned) = t.vanish(request, budget);
    assert_eq!(outcome, Stored);
    cleaned
}

fn gift_wrap(n: u8, recipient: &Pubkey, created_at: u64) -> Event {
    event(n, 200, 1059, created_at, &[&["p", &hex(recipient)]])
}

fn by_author(author: u8) -> Filter {
    Filter {
        authors: Some(vec![[author; 32]]),
        ..Filter::default()
    }
}

fn numbered(n: u32, author: u8, kind: u16, created_at: u64, tags: &[&[&str]]) -> Event {
    let mut ev = event(0, author, kind, created_at, tags);
    ev.id[..4].copy_from_slice(&n.wrapping_mul(0x9e37_79b1).to_be_bytes());
    ev.id[4..8].copy_from_slice(&n.to_be_bytes());
    ev
}

fn assert_only_visible(t: &TestStore, hidden: &[Event], visible: &[Id]) {
    assert_eq!(t.all(), visible);
    for filter in [
        Filter::default(),
        by_author(1),
        Filter {
            kinds: Some(vec![1, 1059]),
            ..by_author(1)
        },
        Filter {
            kinds: Some(vec![1, 1059]),
            ..Filter::default()
        },
        tag_filter(b'p', &[&hex(&[1; 32])]),
        Filter {
            ids: Some(hidden.iter().map(|ev| ev.id).collect()),
            ..Filter::default()
        },
        Filter {
            authors: Some((0..20).map(|author| [author; 32]).collect()),
            since: Some(0),
            ..Filter::default()
        },
    ] {
        let found = t.query(filter.clone());
        assert!(found.iter().all(|id| visible.contains(id)), "{filter:?}");
        let counted = t.store.count_all(vec![filter.clone()], NOW).unwrap();
        assert_eq!(counted, found.len() as u64, "{filter:?}");
    }
    for ev in hidden {
        assert!(!t.store.contains(&ev.id).unwrap());
    }
    let snapshot = t.store.snapshot().unwrap();
    let mut readable = Vec::new();
    for serial in 1..snapshot.next_serial().unwrap() {
        let record = snapshot.record(serial).unwrap();
        assert_eq!(snapshot.contains(serial).unwrap(), record.is_some());
        readable.extend(record.map(|record| *record.id()));
    }
    readable.sort_unstable();
    let mut expected = visible.to_vec();
    expected.sort_unstable();
    assert_eq!(readable, expected);
}

#[test]
fn 依頼時刻以前の本人のイベントを_kind_によらず消し依頼自体は残す() {
    let t = TestStore::new();
    let mut events = Vec::new();
    for (n, kind) in [0, 1, 3, 5, 1059, 10002, 30023].into_iter().enumerate() {
        let n = n as u8 * 3 + 1;
        events.push(event(n, 1, kind, 99, &[&["d", "old"]]));
        events.push(event(n + 1, 2, kind, 99, &[&["d", "old"]]));
    }
    events.push(event(100, 1, 1, 100, &[]));
    events.push(event(101, 1, 1, 101, &[]));
    events.push(event(102, 1, 62, 50, &[&["relay", "wss://relay.example"]]));
    t.write_many(&events);

    let cleaned = accept(&t, &request(110, 1, 100), BUDGET);
    assert_eq!((cleaned.removed, cleaned.has_backlog), (8, false));
    let (mine, others): (Vec<Event>, Vec<Event>) =
        events.into_iter().partition(|ev| ev.pubkey == [1; 32]);
    let is_kept = |ev: &&Event| t.store.contains(&ev.id).unwrap();
    let kept: Vec<u8> = mine.iter().filter(is_kept).map(|ev| ev.id[0]).collect();
    assert_eq!(kept, [101, 102]);
    assert!(others.iter().all(|ev| t.store.contains(&ev.id).unwrap()));
    assert_eq!(t.query(by_author(1)), [id(101), id(110), id(102)]);
    assert_eq!(t.entries("events"), 3 + others.len() as u64);
    t.verify();
}

#[test]
fn 消したイベントの再投稿を拒否し依頼より新しいイベントは受け付ける() {
    for budget in [0, BUDGET] {
        let t = TestStore::new();
        let old = [
            event(1, 1, 1, 99, &[]),
            event(2, 1, 5, 100, &[&["e", &hex(&id(9))]]),
            gift_wrap(3, &[1; 32], 100),
        ];
        t.write_many(&old);
        accept(&t, &request(50, 1, 100), budget);
        assert_eq!(t.write_many(&old), [Vanished; 3], "budget {budget}");
        assert!(!Vanished.is_stored() && !Vanished.should_broadcast());

        assert_eq!(t.write(&event(4, 1, 0, 100, &[])), Vanished);
        let newer = [
            event(6, 1, 1, 101, &[]),
            gift_wrap(7, &[1; 32], 101),
            event(8, 2, 1, 1, &[]),
        ];
        assert_eq!(t.write_many(&newer), [Stored; 3]);
        t.clean_all(NOW);
        let t = t.reopen();
        assert_eq!(t.write_many(&old), [Vanished; 3]);
        assert_eq!(t.all(), [id(6), id(7), id(50), id(8)]);
        t.verify();
    }
}

#[test]
fn 依頼より後に届いた_gift_wrap_は時刻が古くても受け付け次の依頼で消す() {
    let to_two = event(
        3,
        200,
        1059,
        90,
        &[&["p", &hex(&[2; 32])], &["p", &hex(&[1; 32])]],
    );
    for (first_budget, second_budget) in [(0, 0), (0, BUDGET), (BUDGET, 0), (BUDGET, BUDGET)] {
        let t = TestStore::new();
        let old = [gift_wrap(1, &[1; 32], 100), to_two.clone()];
        let late = [gift_wrap(11, &[1; 32], 100), gift_wrap(12, &[1; 32], 0)];
        t.write_many(&old);
        accept(&t, &request(50, 1, 100), first_budget);
        assert_eq!(t.write_many(&late), [Stored; 2]);
        assert_eq!(t.all(), [id(11), id(50), id(12)]);
        assert_eq!(t.write_many(&old), [Vanished; 2]);
        assert_eq!(t.write_many(&late), [Duplicate; 2]);
        if first_budget > 0 {
            t.clean_all(NOW);
            assert_eq!(t.store.stats().unwrap().vanished_wraps, 2);
        }
        let t = t.reopen();
        assert_eq!(t.all(), [id(11), id(50), id(12)]);

        accept(&t, &request(51, 1, 101), second_budget);
        assert_eq!(t.all(), [id(51), id(50)]);
        assert_eq!(t.write_many(&late), [Vanished; 2]);
        t.clean_all(NOW);
        assert_eq!(t.write_many(&[old, late].concat()), [Vanished; 4]);
        assert_eq!(t.entries("events"), 2);
        assert_eq!(t.store.stats().unwrap().vanished_wraps, 4);
        t.verify();
    }
}

#[test]
fn 消した_gift_wrap_の記録が上限に達したら_その宛先だけ依頼の時刻で拒否する() {
    const LIMIT: u64 = 3;
    let limited = |max_vanished_wraps| StoreOptions {
        max_vanished_wraps,
        ..options()
    };
    let old: Vec<Event> = (0..5)
        .map(|n| gift_wrap(n, &[1; 32], 90 + u64::from(n)))
        .collect();
    for budget in [0, 3, 8, BUDGET] {
        let t = TestStore::with(&limited(LIMIT));
        t.write_many(&old);
        accept(&t, &request(50, 1, 100), budget);
        clean_all(&t.store, NOW, budget.max(1));
        assert_eq!(t.all(), [id(50)]);
        assert!(t.store.stats().unwrap().vanished_wraps <= LIMIT);
        assert_eq!(t.write_many(&old), [Vanished; 5]);
        assert_eq!(t.write(&gift_wrap(10, &[1; 32], 100)), Vanished);
        assert_eq!(t.write(&gift_wrap(11, &[1; 32], 101)), Stored);
        assert_eq!(t.write(&gift_wrap(12, &[2; 32], 100)), Stored);
        t.verify();

        let t = t.reopen_with(&limited(1_000));
        assert_eq!(t.write_many(&old), [Vanished; 5]);
        let recorded = t.store.stats().unwrap().vanished_wraps;
        accept(&t, &request(51, 1, 200), BUDGET);
        accept(&t, &request(52, 2, 200), BUDGET);
        t.clean_all(NOW);
        assert_eq!(t.store.stats().unwrap().vanished_wraps, recorded + 2);
        assert_eq!(t.write_many(&old), [Vanished; 5]);
        assert_eq!(t.write(&gift_wrap(10, &[1; 32], 100)), Vanished);
        assert_eq!(t.write(&gift_wrap(11, &[1; 32], 101)), Vanished);
        assert_eq!(t.write(&gift_wrap(12, &[2; 32], 100)), Vanished);
        assert_eq!(t.write(&gift_wrap(13, &[1; 32], 101)), Stored);
        assert_eq!(t.write(&gift_wrap(14, &[2; 32], 100)), Stored);
        t.verify();
    }
}

#[test]
fn gift_wrap_の記録が上限に達している間の依頼は_消すものが無くても時刻で拒否する() {
    let t = TestStore::with(&StoreOptions {
        max_vanished_wraps: 1,
        ..options()
    });
    t.write(&gift_wrap(1, &[1; 32], 90));
    accept(&t, &request(50, 1, 100), BUDGET);
    assert_eq!(t.write(&gift_wrap(2, &[1; 32], 90)), Stored);
    accept(&t, &request(51, 2, 100), BUDGET);
    assert_eq!(t.write(&gift_wrap(3, &[2; 32], 100)), Vanished);
    assert_eq!(t.write(&gift_wrap(4, &[2; 32], 101)), Stored);
    assert_eq!(t.write(&gift_wrap(5, &[3; 32], 0)), Stored);
    assert_eq!(t.store.stats().unwrap().vanished_wraps, 1);
    t.verify();
}

#[test]
fn 古い依頼を後から送っても_gift_wrap_は消えない() {
    let t = TestStore::new();
    accept(&t, &request(50, 1, 100), BUDGET);
    let late = gift_wrap(1, &[1; 32], 10);
    t.write(&late);
    accept(&t, &request(51, 1, 99), BUDGET);
    assert_eq!(t.vanish(&request(50, 1, 100), BUDGET).0, Duplicate);
    assert!(t.store.contains(&late.id).unwrap());
    t.verify();
}

#[test]
fn 複数の依頼は最も新しい時刻が有効になる() {
    let t = TestStore::new();
    t.write(&event(1, 1, 1, 150, &[]));
    accept(&t, &request(50, 1, 100), BUDGET);
    assert!(t.store.contains(&id(1)).unwrap());
    accept(&t, &request(51, 1, 200), BUDGET);
    assert!(!t.store.contains(&id(1)).unwrap());
    accept(&t, &request(52, 1, 120), BUDGET);
    for (n, created_at, expected) in [(2, 121, Vanished), (3, 200, Vanished), (4, 201, Stored)] {
        assert_eq!(t.write(&event(n, 1, 1, created_at, &[])), expected);
    }
    assert_eq!(t.all(), [id(4), id(51), id(52), id(50)]);
    let stats = t.store.stats().unwrap();
    assert_eq!((stats.vanish_marks, stats.vanishing), (1, 0));
    t.verify();
}

#[test]
fn 他人のイベントは消せない() {
    let mut same_in_index = [1; 32];
    same_in_index[16] = 9;
    let mine = hex(&[1; 32]);
    let by_similar_key = Event {
        pubkey: same_in_index,
        ..event(1, 0, 1, 10, &[])
    };
    let untouched = [
        by_similar_key,
        event(2, 2, 1, 10, &[&["p", &mine]]),
        event(3, 2, 4, 10, &[&["p", &mine]]),
        event(4, 2, 1058, 10, &[&["p", &mine]]),
        event(5, 2, 1060, 10, &[&["p", &mine]]),
        gift_wrap(6, &[2; 32], 10),
        gift_wrap(7, &same_in_index, 10),
        event(8, 2, 1059, 10, &[&["P", &mine], &["e", &mine]]),
        event(9, 2, 1059, 10, &[&["p", &format!("{mine}00")]]),
        event(10, 2, 1059, 10, &[]),
    ];
    for budget in [0, BUDGET] {
        let t = TestStore::new();
        t.write_many(&untouched);
        t.write(&event(20, 1, 1, 10, &[]));
        accept(&t, &request(50, 1, 500), budget);
        for step in 0..100 {
            assert!(untouched.iter().all(|ev| t.store.contains(&ev.id).unwrap()));
            assert_eq!(t.all().len(), 1 + untouched.len(), "{step} 回目");
            if !t.store.clean_up(NOW, 1).unwrap().has_backlog {
                break;
            }
        }
        assert_eq!(t.entries("events"), 1 + untouched.len() as u64);
        assert_eq!(t.store.stats().unwrap().vanishing, 0);
        assert_eq!(t.write_many(&untouched), [Duplicate; 10]);
        t.verify();
    }
}

#[test]
fn gift_wrap_は宛先の依頼で消え送信者以外の依頼では消えない() {
    let wrap = gift_wrap(1, &[1; 32], 100);
    let to_two = event(
        2,
        201,
        1059,
        100,
        &[&["p", &hex(&[1; 32])], &["p", &hex(&[2; 32])]],
    );
    for (requester, expected) in [
        (1, vec![]),
        (2, vec![1]),
        (3, vec![1, 2]),
        (200, vec![2]),
        (201, vec![1]),
    ] {
        let t = TestStore::new();
        t.write_many(&[wrap.clone(), to_two.clone()]);
        accept(&t, &request(50, requester, 100), BUDGET);
        let kept: Vec<u8> = [1, 2]
            .into_iter()
            .filter(|n| t.store.contains(&id(*n)).unwrap())
            .collect();
        assert_eq!(kept, expected, "依頼者 {requester}");
        t.verify();
    }
}

#[test]
fn 多数のイベントは分割して消し依頼を記録した時点から見えない() {
    const EVENTS: u32 = 600;
    const STEP: usize = 100;
    let mut t = TestStore::new();
    let mine = hex(&[1; 32]);
    let mut hidden: Vec<Event> = (0..EVENTS)
        .map(|n| numbered(n, 1, 1, u64::from(n % 50), &[&["t", "x"]]))
        .collect();
    hidden.extend((0..EVENTS).map(|n| {
        let tags: [&[&str]; 2] = [&["p", &mine], &["expiration", "5000"]];
        numbered(EVENTS + n, 3, 1059, u64::from(n % 50), &tags)
    }));
    t.write_many(&hidden);
    let kept = [event(1, 1, 1, 900, &[]), event(2, 2, 1, 800, &[])];
    t.write_many(&kept);

    let ask = request(3, 1, 700);
    assert!(accept(&t, &ask, STEP).has_backlog);
    let visible = [id(1), id(2), id(3)];
    let index_entries = |t: &TestStore| -> u64 {
        let databases = t.store.stats().unwrap().databases;
        let indexes = databases.iter().filter(|db| db.name.starts_with("by_"));
        indexes.map(|db| db.entries).sum()
    };
    let mut steps = 0;
    loop {
        if steps % 10 == 0 {
            assert_only_visible(&t, &hidden, &visible);
            t.verify();
            t = t.reopen();
            assert_only_visible(&t, &hidden, &visible);
        }
        assert!(t.all() == visible, "{steps} 回目");
        let (entries, removing) = (index_entries(&t), t.entries("removing"));
        let cleaned = t.store.clean_up(NOW, STEP).unwrap();
        assert!(entries - index_entries(&t) <= STEP as u64);
        assert!(t.entries("removing") <= removing + STEP as u64);
        steps += 1;
        if !cleaned.has_backlog {
            break;
        }
    }
    assert!(steps > 50, "{steps} 回");
    assert_eq!(t.entries("events"), 3);
    assert_eq!(t.entries("vanishing"), 0);
    assert_eq!(t.entries("vanished"), 1);
    assert_only_visible(&t, &hidden, &visible);
    t.verify();
}

#[test]
fn 宛先でない言及が大量にあっても_1_回の処理量は_budget_に収まる() {
    const MENTIONS: u32 = 2_000;
    let t = TestStore::new();
    let mine = hex(&[1; 32]);
    let mentions: Vec<Event> = (0..MENTIONS)
        .map(|n| numbered(n, 2, 1, u64::from(n), &[&["p", &mine]]))
        .collect();
    t.write_many(&mentions);
    let wrap = gift_wrap(1, &[1; 32], 0);
    t.write(&wrap);

    let mut has_backlog = accept(&t, &request(3, 1, 5_000), 0).has_backlog;
    let mut steps = 0;
    while has_backlog {
        assert!(!t.store.contains(&wrap.id).unwrap());
        has_backlog = t.store.clean_up(NOW, 10).unwrap().has_backlog;
        steps += 1;
    }
    assert!(steps >= MENTIONS / 100, "{steps} 回");
    assert_eq!(t.entries("events"), u64::from(MENTIONS) + 1);
    t.verify();
}

#[test]
fn 完了前に新しい依頼が届いたら範囲を広げて続ける() {
    let t = TestStore::new();
    let events: Vec<Event> = (0..100)
        .map(|n| numbered(n, 1, 1, u64::from(n), &[]))
        .collect();
    t.write_many(&events);
    let visible = |t: &TestStore| t.store.count_all(vec![by_author(1)], NOW).unwrap();
    accept(&t, &request(200, 1, 49), 0);
    assert_eq!(visible(&t), 1 + 50);
    for _ in 0..5 {
        assert!(t.store.clean_up(NOW, 20).unwrap().has_backlog);
    }
    accept(&t, &request(201, 1, 79), 0);
    assert_eq!(visible(&t), 2 + 20);
    accept(&t, &request(202, 1, 60), 0);
    assert_eq!(visible(&t), 3 + 20);
    t.verify();
    t.clean_all(NOW);
    assert_eq!(visible(&t), 3 + 20);
    assert_eq!(t.entries("events"), 3 + 20);
    t.verify();
}

#[test]
fn 消去途中の置換可能イベントは次のイベントの判定に影響しない() {
    for budget in [0, BUDGET] {
        let t = TestStore::new();
        t.write_many(&[
            event(1, 1, 10002, 100, &[]),
            event(2, 1, 30023, 100, &[&["d", "x"]]),
            event(3, 1, 30023, 300, &[&["d", "y"]]),
        ]);
        accept(&t, &request(50, 1, 200), budget);
        let outcomes = t.write_many(&[
            event(11, 1, 10002, 200, &[]),
            event(12, 1, 10002, 201, &[]),
            event(13, 1, 30023, 201, &[&["d", "x"]]),
            event(14, 1, 30023, 250, &[&["d", "y"]]),
            event(15, 1, 30023, 301, &[&["d", "y"]]),
        ]);
        assert_eq!(outcomes, [Vanished, Stored, Stored, Superseded, Replaced]);
        t.clean_all(NOW);
        assert_eq!(t.all(), [id(15), id(12), id(13), id(50)]);
        t.verify();
    }
}

#[test]
fn 期限付きのイベントと依頼を扱える() {
    let expiring: &[&[&str]] = &[&["expiration", "1100"]];
    for budget in [0, BUDGET] {
        let t = TestStore::new();
        let ev = event(1, 1, 1, 100, expiring);
        t.write(&ev);
        let expired = event(40, 1, 62, 500, &[&["expiration", "1000"]]);
        assert_eq!(t.vanish(&expired, budget).0, Expired);
        assert!(t.store.contains(&ev.id).unwrap());

        let asked = event(41, 1, 62, 500, expiring);
        accept(&t, &asked, budget);
        assert_eq!(t.all(), [asked.id]);
        clean_all(&t.store, 1_100, 3);
        assert_eq!(t.entries("events"), 0, "依頼も期限が来れば消える");
        assert_eq!(t.entries("by_expiration"), 0);
        assert_eq!(t.write_at(&event(2, 1, 1, 500, &[]), 1_100), Vanished);
        t.verify();
    }
}

#[test]
fn 同じ依頼の再送は重複になり保存だけされていた依頼は適用する() {
    let t = TestStore::new();
    let ask = request(50, 1, 100);
    t.write(&event(1, 1, 1, 100, &[]));
    assert_eq!(t.write(&ask), Stored);
    assert!(
        t.store.contains(&id(1)).unwrap(),
        "通常のイベントとして書き込んだ依頼は保存するだけ"
    );
    accept(&t, &ask, BUDGET);
    assert!(!t.store.contains(&id(1)).unwrap());
    assert_eq!(t.vanish(&ask, BUDGET).0, Duplicate);
    assert_eq!(t.write(&ask), Duplicate);
    assert_eq!(t.all(), [ask.id]);
    t.verify();
}

#[test]
fn 同じバッチに並ぶ書き込みと依頼を順番どおりに適用する() {
    let (before, after) = (event(1, 1, 1, 50, &[]), event(2, 1, 1, 60, &[]));
    let (ask, another) = (request(3, 1, 100), request(4, 2, 100));
    let theirs = event(5, 2, 1, 101, &[]);
    let json = &b"{}"[..];
    let items = [
        WriteItem::event(&before, json),
        WriteItem::vanish_request(&ask, json),
        WriteItem::event(&after, json),
        WriteItem::vanish_request(&another, json),
        WriteItem::event(&theirs, json),
        WriteItem::vanish_request(&ask, json),
        WriteItem::event(&before, json),
    ];
    for budget in [1, 20, BUDGET] {
        let t = TestStore::new();
        let mut outcomes = Vec::new();
        while outcomes.len() < items.len() {
            let rest = items[outcomes.len()..].iter().copied();
            outcomes.extend(t.store.write_batch(rest, NOW, budget).unwrap().outcomes);
        }
        let expected = [
            Stored, Stored, Vanished, Stored, Stored, Duplicate, Vanished,
        ];
        assert_eq!(outcomes, expected, "budget {budget}");
        assert_eq!(t.all(), [theirs.id, ask.id, another.id]);
        t.clean_all(NOW);
        assert_eq!(t.entries("events"), 3);
        t.verify();
    }
}

#[test]
fn kind_62_以外は依頼として受け付けない() {
    let t = TestStore::new();
    let ev = event(1, 1, 1, 100, &[]);
    let result = request_vanish(&t.store, &ev, b"{}", NOW, BUDGET);
    assert!(matches!(result, Err(StoreError::NotVanishRequest)));
    assert!(t.all().is_empty());
}

#[test]
fn 消去マーカーの上限に達したら消すものが無い公開鍵の依頼だけを拒否する() {
    const LIMIT: u64 = 3;
    let with_event = event(20, 10, 1, 50, &[]);
    let with_wrap = gift_wrap(21, &[11; 32], 50);
    let with_newer_event = event(22, 12, 1, 101, &[]);
    for budget in [0, BUDGET] {
        let t = TestStore::with(&StoreOptions {
            max_vanish_marks: LIMIT,
            ..options()
        });
        t.write_many(&[
            with_event.clone(),
            with_wrap.clone(),
            with_newer_event.clone(),
        ]);
        for author in 1..=LIMIT as u8 {
            accept(&t, &request(author, author, 100), budget);
        }
        for author in [12, 13] {
            let refused = t.vanish(&request(30, author, 100), budget);
            assert_eq!(refused.0, VanishLimitReached);
            assert!(!t.store.contains(&id(30)).unwrap());
            assert_eq!(t.write(&event(author, author, 1, 1, &[])), Stored);
        }
        assert_eq!(t.store.stats().unwrap().vanish_marks, LIMIT);

        accept(&t, &request(31, 1, 200), budget);
        assert_eq!(t.write(&event(40, 1, 1, 200, &[])), Vanished);
        assert_eq!(t.write(&event(41, 2, 1, 100, &[])), Vanished);
        accept(&t, &request(32, 10, 100), budget);
        accept(&t, &request(33, 11, 100), budget);
        assert_eq!(
            t.write_many(&[with_event.clone(), with_wrap.clone()]),
            [Vanished; 2]
        );
        assert!(t.store.contains(&with_newer_event.id).unwrap());
        assert_eq!(t.store.stats().unwrap().vanish_marks, LIMIT + 2);
        t.clean_all(NOW);
        t.verify();
    }
}

fn store_with_mentions(max_vanish_marks: u64, mentioned: &Pubkey) -> TestStore {
    let t = TestStore::with(&StoreOptions {
        max_vanish_marks,
        ..options()
    });
    let mentions: Vec<Event> = (0..100)
        .map(|n| numbered(n, 2, 1, 50, &[&["p", &hex(mentioned)]]))
        .collect();
    t.write_many(&mentions);
    t
}

#[test]
fn 消去マーカーの上限に達していても_対象の有無を調べ切れない依頼は受け付ける() {
    let t = store_with_mentions(0, &[1; 32]);
    t.write(&gift_wrap(1, &[1; 32], 10));
    accept(&t, &request(200, 1, 100), 0);
    t.clean_all(NOW);
    assert!(!t.store.contains(&id(1)).unwrap());
    assert_eq!(t.all().len(), 101);
    t.verify();
}

#[test]
fn 対象の有無を調べた処理量を_同じバッチの予算に数える() {
    let requests = [request(200, 1, 100), request(201, 3, 100)].map(|ask| (json(&ask), ask));
    for (max_vanish_marks, handled) in [(10, 2), (0, 1)] {
        let t = store_with_mentions(max_vanish_marks, &[1; 32]);
        let items = requests
            .iter()
            .map(|(json, ask)| WriteItem::vanish_request(ask, json));
        let written = t.store.write_batch(items, NOW, 20).unwrap();
        assert_eq!(written.outcomes, vec![Stored; handled]);
    }
}

#[test]
fn 削除依頼と期限の適用を無効にしても消去は有効なままになる() {
    let t = TestStore::with(&StoreOptions {
        apply_deletion_requests: false,
        apply_expirations: false,
        ..options()
    });
    let (mine, wrap) = (event(1, 1, 1, 50, &[]), gift_wrap(2, &[1; 32], 50));
    let ask = event(3, 1, 62, 100, &[&["expiration", "1"]]);
    let deletion = event(
        4,
        1,
        5,
        200,
        &[&["e", &hex(&ask.id)], &["e", &hex(&mine.id)]],
    );
    t.write_many(&[mine.clone(), wrap.clone()]);
    accept(&t, &ask, BUDGET);
    assert_eq!(t.write(&deletion), Stored);
    assert_eq!(t.write_many(&[mine, wrap]), [Vanished; 2]);
    t.clean_all(NOW);
    assert_eq!(t.store.stats().unwrap().events, 2);
    assert!(t.store.contains(&ask.id).unwrap());
    t.verify();
}

#[test]
fn 保存できる空きが無くなっても依頼を受け付けて領域を空ける() {
    let t = TestStore::with(&StoreOptions {
        map_size: 4 * 1024 * 1024,
        reserved_size: 1024 * 1024,
        ..options()
    });
    let body = vec![b'x'; 3_000];
    let mut stored = 0;
    for n in 0.. {
        let ev = numbered(n, 1, 1, u64::from(n), &[&["t", "x"]]);
        match write_one(&t.store, &ev, &body).unwrap() {
            Stored => stored += 1,
            Full => break,
            other => panic!("{other:?}"),
        }
    }
    assert!(stored > 100, "{stored} 件");
    let ask = request(200, 1, 1_000_000);
    let too_large = vec![b'x'; 8 * 1024 * 1024];
    let refused = request_vanish(&t.store, &ask, &too_large, NOW, BUDGET).unwrap();
    assert_eq!(refused.0, Full);
    assert_eq!(t.all().len(), stored);
    t.verify();

    accept(&t, &ask, BUDGET);
    assert_eq!(t.all(), [ask.id]);
    t.clean_all(NOW);
    assert_eq!(t.entries("events"), 1);
    let again = numbered(0, 2, 1, 1, &[]);
    assert_eq!(write_one(&t.store, &again, &body).unwrap(), Stored);
    t.verify();
}

#[test]
fn 消去の途中のイベントが残っていることを_全件を返したかの判定で漏らさない() {
    let t = TestStore::new();
    t.write_many(&[event(1, 1, 1, 50, &[]), event(2, 2, 1, 60, &[])]);
    let filter = Filter {
        kinds: Some(vec![1]),
        limit: Some(1),
        ..Filter::default()
    };
    let completeness = || {
        let (ids, query) = finished_query(&t.store, vec![filter.clone()], NOW, BUDGET);
        assert_eq!(ids, [id(2)]);
        t.store.completeness(&query).unwrap()
    };
    assert_eq!(completeness(), Completeness::HasMore);
    accept(&t, &request(3, 1, 100), 0);
    assert_eq!(completeness(), Completeness::Unknown);
    t.clean_all(NOW);
    assert_eq!(completeness(), Completeness::Complete);
}

#[test]
fn 走査中のクエリと件数集計にも依頼がすぐ反映される() {
    const EVENTS: usize = 40;
    let t = TestStore::new();
    let events: Vec<Event> = (0..EVENTS as u32)
        .map(|n| numbered(n, 1 + n as u8 % 2, 1, u64::from(n), &[]))
        .collect();
    t.write_many(&events);
    let filter = Filter {
        kinds: Some(vec![1]),
        ..Filter::default()
    };
    let mut query = Query::new(vec![filter.clone()], NOW);
    let mut count = Count::new(vec![filter], NOW);
    let mut found: Vec<Pubkey> = Vec::new();
    let mut step = |found: &mut Vec<Pubkey>| {
        let progress = t.store.query_step(&mut query, 10, |rec| {
            found.push(*rec.pubkey());
            ControlFlow::Continue(())
        });
        let is_query_done = progress.unwrap() == Progress::Done;
        let is_count_done = t.store.count_step(&mut count, 10).unwrap() == Progress::Done;
        (is_query_done && is_count_done, count.total() as usize)
    };
    let (_, counted) = step(&mut found);
    let returned = found.len();
    assert!((1..20).contains(&returned) && (1..20).contains(&counted));

    accept(&t, &request(200, 1, EVENTS as u64), 0);
    let total = loop {
        if let (true, total) = step(&mut found) {
            break total;
        }
    };
    assert!(found[returned..].iter().all(|author| *author == [2; 32]));
    let by_other_before = |passed: usize| {
        let left = &events[..EVENTS - passed];
        left.iter().filter(|ev| ev.pubkey == [2; 32]).count()
    };
    assert_eq!(found.len() - returned, by_other_before(returned));
    assert_eq!(total - counted, by_other_before(counted));
}

#[test]
fn 依頼の受け付けが返った後はどのスレッドからも消えたイベントが見えない() {
    const ROUNDS: u8 = 20;
    let t = TestStore::new();
    for round in 1..=ROUNDS {
        let events: Vec<Event> = (0..40)
            .map(|n| numbered(u32::from(round) * 100 + n, round, 1, u64::from(n), &[]))
            .collect();
        t.write_many(&events);
        let (is_accepted, is_finished) = (AtomicBool::new(false), AtomicBool::new(false));
        std::thread::scope(|scope| {
            for _ in 0..3 {
                scope.spawn(|| {
                    let store = t.store.clone();
                    let mut checked = 0;
                    while checked < 5 || !is_finished.load(Ordering::Acquire) {
                        let must_be_hidden = is_accepted.load(Ordering::Acquire);
                        let filter = Filter {
                            kinds: Some(vec![1]),
                            ..by_author(round)
                        };
                        let count = store.count_all(vec![filter.clone()], NOW).unwrap();
                        let found = query_ids(&store, vec![filter], NOW, usize::MAX);
                        let contained = store.contains(&events[0].id).unwrap();
                        if must_be_hidden {
                            assert_eq!((count, found.len(), contained), (0, 0, false));
                            checked += 1;
                        }
                    }
                });
            }
            let cleaned = accept(&t, &request(200 + round, round, 100), 0);
            is_accepted.store(true, Ordering::Release);
            assert!(cleaned.has_backlog);
            while t.store.clean_up(NOW, 7).unwrap().has_backlog {}
            is_finished.store(true, Ordering::Release);
        });
    }
    t.verify();
}

fn copy_without_vanish_databases(from: &Path, to: &Path) {
    for name in OLD_DATABASES {
        put_all_raw(to, name, &read_raw(from, name));
    }
}

#[test]
fn 消去用のデータベースが無い既存のファイルをそのまま開いて使える() {
    let t = TestStore::new();
    let events = [
        event(1, 1, 1, 100, &[&["t", "x"]]),
        event(2, 1, 30023, 101, &[&["d", "x"], &["expiration", "5000"]]),
        event(3, 2, 1, 102, &[]),
        gift_wrap(4, &[1; 32], 103),
        event(5, 1, 1, 104, &[]),
    ];
    t.write_many(&events);
    write_in_steps(&t.store, &[request_for(6, 1, &events[4..])], NOW, 1);
    assert_eq!(t.entries("removing"), 1);

    let old_file = temp_dir();
    let t = t.edit(|dir| copy_without_vanish_databases(dir, old_file.path()));
    let expected = t.all();
    let t = TestStore {
        store: open(old_file.path()),
        dir: old_file,
    };
    assert_eq!(t.all(), expected);
    assert_eq!((t.entries("vanished"), t.entries("vanishing")), (0, 0));
    t.verify();
    accept(&t, &request(50, 1, 1_000), 0);
    assert_eq!(t.all(), [id(50), id(3)]);

    let still_old = temp_dir();
    let t = t.edit(|dir| copy_without_vanish_databases(dir, still_old.path()));
    t.clean_all(NOW);
    assert_eq!(t.entries("events"), 2);
    t.verify();
    let without_marks = open(still_old.path());
    without_marks.verify().unwrap();
    assert_eq!(without_marks.stats().unwrap().vanish_marks, 0);
}

fn is_corrupt<T>(result: Result<T, StoreError>) -> bool {
    matches!(result, Err(StoreError::Corrupt(_)))
}

#[test]
fn 進み具合が破損していても始めからやり直して完了する() {
    for broken in [&b""[..], &[0; 48], &[9; 49], &[0; 41]] {
        let t = TestStore::new();
        let events: Vec<Event> = (0..20)
            .map(|n| numbered(n, 1, 1, u64::from(n), &[]))
            .collect();
        t.write_many(&events);
        t.write(&event(2, 1, 1, 200, &[]));
        accept(&t, &request(1, 1, 100), 0);
        let t = t.edit(|dir| {
            put_raw(dir, "vanishing", &[1; 32], broken);
            put_raw(dir, "vanishing", &[2; 32], broken);
            put_raw(dir, "vanishing", b"short", broken);
        });
        assert!(is_corrupt(t.store.verify()));
        assert_eq!(t.all(), [id(2), id(1)]);
        assert_eq!(t.clean_all(NOW).damaged, 2);
        assert_eq!(t.entries("vanishing"), 0);
        assert_eq!(t.entries("events"), 2);
        t.verify();
    }
}

#[test]
fn 破損した消去マーカーは該当する公開鍵の書き込みだけを失敗させ次の依頼で直る() {
    let t = TestStore::new().edit(|dir| put_raw(dir, "vanished", &[1; 32], b"broken"));
    assert!(is_corrupt(t.store.verify()));
    let mine = event(1, 1, 1, 100, &[]);
    assert!(is_corrupt(write_one(&t.store, &mine, b"{}")));
    let to_me = gift_wrap(2, &[1; 32], 100);
    assert_eq!(t.write(&to_me), Stored);
    assert_eq!(t.write(&event(3, 2, 1, 100, &[])), Stored);
    accept(&t, &request(50, 1, 100), BUDGET);
    assert_eq!(t.write_many(&[mine, to_me]), [Vanished; 2]);
    t.verify();
}

#[test]
fn 読めないレコードとインデックス項目があっても消去は完了する() {
    let t = TestStore::new();
    let mine = [1u8; 16];
    t.write_many(&[
        event(1, 1, 1, 10, &[]),
        event(2, 1, 1, 20, &[]),
        event(3, 1, 1, 30, &[]),
        event(4, 2, 1, 40, &[]),
    ]);
    let short_key = [&mine[..], &(!25u64).to_be_bytes(), &[0; 3]].concat();
    let missing = [
        &mine[..],
        &(!15u64).to_be_bytes(),
        &[7; 8],
        &(99u64 << 1).to_be_bytes(),
    ]
    .concat();
    let t = t.edit(|dir| {
        put_raw(dir, "events", &2u64.to_be_bytes(), b"broken");
        put_raw(dir, "by_author", &short_key, &[]);
        put_raw(dir, "by_author", &missing, &[]);
    });
    accept(&t, &request(50, 1, 100), 0);
    let cleaned = clean_all(&t.store, NOW, 1);
    assert_eq!((cleaned.removed, cleaned.damaged), (3, 2));
    assert_eq!(t.entries("events"), 2);
    let visible = query_ids(&t.store, vec![by_author(2)], NOW, usize::MAX);
    assert_eq!(visible, [id(4)]);
}
