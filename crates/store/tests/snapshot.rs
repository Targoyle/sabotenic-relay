mod common;

use std::ops::Range;

use common::*;
use sabotenic_proto::{Event, EventView, Filter, Id};
use sabotenic_store::{Query, Snapshot, StoreError};

fn serials(snapshot: &Snapshot<'_>, range: Range<u64>) -> Vec<u64> {
    let found = snapshot.serials(range).unwrap();
    found.map(|serial| serial.unwrap()).collect()
}

#[test]
fn 保存順に通し番号が付きその順で走査できる() {
    let t = TestStore::new();
    assert_eq!(t.store.snapshot().unwrap().next_serial().unwrap(), 1);
    t.write_many(&[event(1, 1, 1, 300, &[]), event(2, 1, 1, 100, &[])]);
    t.write(&event(3, 1, 1, 200, &[]));

    let snapshot = t.store.snapshot().unwrap();
    assert_eq!(snapshot.next_serial().unwrap(), 4);
    assert_eq!(serials(&snapshot, 0..u64::MAX), [1, 2, 3]);
    assert_eq!(serials(&snapshot, 2..3), [2]);
    for empty in [3..3, Range { start: 3, end: 1 }, 4..9] {
        assert!(serials(&snapshot, empty.clone()).is_empty(), "{empty:?}");
    }
    for serial in 1..=3 {
        let record = snapshot.record(serial).unwrap().unwrap();
        assert_eq!(record.id(), &id(serial as u8));
        assert!(snapshot.contains(serial).unwrap());
    }
    for unknown in [0, 4, u64::MAX] {
        assert!(snapshot.record(unknown).unwrap().is_none(), "{unknown}");
        assert!(!snapshot.contains(unknown).unwrap(), "{unknown}");
    }
}

#[test]
fn スナップショット作成後の書き込みは見えない() {
    let t = TestStore::new();
    t.write(&event(1, 1, 1, 1, &[]));
    let before = t.store.snapshot().unwrap();
    t.write(&event(2, 1, 1, 2, &[]));
    assert_eq!(before.next_serial().unwrap(), 2);
    assert_eq!(serials(&before, 0..u64::MAX), [1]);
    assert!(before.record(2).unwrap().is_none());
    let after = t.store.snapshot().unwrap();
    assert_eq!(after.next_serial().unwrap(), 3);
    assert!(after.contains(2).unwrap());
}

#[test]
fn 削除対象イベントはクリーンアップ完了前から見えない() {
    let t = TestStore::new();
    let many_tags = with_many_tags(event(1, 1, 1, 1, &[]), 300);
    let with_expiration = event(2, 1, 1, 2, &[&["expiration", "5000"]]);
    let targets = [many_tags, with_expiration, event(3, 1, 1, 3, &[])];
    t.write_many(&targets);
    write_in_steps(&t.store, &[request_for(9, 1, &targets[..2])], NOW, 1);
    assert_eq!(t.entries("events"), 4);

    let snapshot = t.store.snapshot().unwrap();
    for removed in [1, 2] {
        assert!(!snapshot.contains(removed).unwrap(), "{removed}");
        assert!(snapshot.record(removed).unwrap().is_none(), "{removed}");
    }
    assert!(snapshot.contains(3).unwrap());
    assert!(snapshot.record(3).unwrap().is_some());
    drop(snapshot);

    t.clean_all(NOW);
    let snapshot = t.store.snapshot().unwrap();
    assert_eq!(serials(&snapshot, 0..u64::MAX), [3, 4]);
    assert_eq!(snapshot.next_serial().unwrap(), 5);
}

fn export(snapshot: &Snapshot<'_>) -> Vec<Id> {
    serials(snapshot, 0..u64::MAX)
        .into_iter()
        .filter_map(|serial| snapshot.record(serial).unwrap())
        .map(|record| *record.id())
        .collect()
}

#[test]
fn 消去の途中でも_全件を読み出した結果に対象は含まれない() {
    const BANNED: [u8; 32] = [1; 32];
    const VANISHED: [u8; 32] = [2; 32];
    let written_by = |author: u8| -> Vec<Event> {
        (0..60)
            .map(|n| numbered(u32::from(author) * 100 + n, author, 1, n.into(), &[]))
            .collect()
    };
    let t = TestStore::new();
    let others = written_by(3);
    let events = [written_by(1), written_by(2), others.clone()].concat();
    t.write_many(&events);
    t.write(&gift_wrap(250, &VANISHED, 10));
    t.write(&gift_wrap(251, &BANNED, 10));
    let opened_before = t.store.snapshot().unwrap();

    let kept = events[20].id;
    let request = event(252, 2, 62, 1_000, &[]);
    t.store.erase_author(&BANNED, &[kept]).unwrap();
    t.store.erase_event(&others[0].id).unwrap();
    t.vanish(&request, 0);
    assert_eq!(export(&opened_before).len(), events.len() + 2);
    drop(opened_before);

    let mut expected = vec![kept];
    expected.extend(others[1..].iter().map(|ev| ev.id));
    expected.extend([id(251), request.id]);
    let t = t.reopen();
    let mut unfinished = 0;
    loop {
        assert_eq!(export(&t.store.snapshot().unwrap()), expected);
        let stats = t.store.stats().unwrap();
        if stats.vanishing + stats.erasing_banned > 0 {
            assert!(t.entries("events") > expected.len() as u64);
            unfinished += 1;
        }
        if !t.store.clean_up(NOW, 7).unwrap().has_backlog {
            break;
        }
    }
    assert!(unfinished > 20, "{unfinished} 回");
    assert_eq!(export(&t.store.snapshot().unwrap()), expected);
    assert_eq!(t.entries("events"), expected.len() as u64);
}

#[test]
fn 実削除の累計は_どの原因でも削除を終えたときに増え_減らない() {
    let t = TestStore::new();
    let removed = || t.store.snapshot().unwrap().removed_so_far().unwrap();
    assert_eq!(removed(), 0);
    let targets = [
        event(1, 1, 1, 1, &[]),
        event(2, 2, 0, 1, &[]),
        event(3, 3, 1, 1, &[&["expiration", "5000"]]),
    ];
    t.write_many(&targets);
    assert_eq!(removed(), 0);

    write_in_steps(&t.store, &[request_for(9, 1, &targets[..1])], NOW, 1);
    t.write(&event(4, 2, 0, 2, &[]));
    t.clean_all(4_999);
    assert_eq!(removed(), 2);
    t.clean_all(5_000);
    assert_eq!(removed(), 3);

    let snapshot = t.store.snapshot().unwrap();
    t.write(&event(5, 2, 0, 3, &[]));
    t.clean_all(5_000);
    assert_eq!(snapshot.removed_so_far().unwrap(), 3);
    assert_eq!(removed(), 4);
    drop(snapshot);

    let banned = [event(6, 6, 1, 1, &[]), event(7, 7, 1, 1, &[])];
    t.write_many(&banned);
    assert!(t.store.erase_event(&banned[0].id).unwrap());
    t.clean_all(5_000);
    assert_eq!(removed(), 5);
    assert!(t.store.erase_author(&banned[1].pubkey, &[]).unwrap());
    t.clean_all(5_000);
    assert_eq!(removed(), 6);
}

#[test]
fn 期限切れは呼び出し側が時刻を渡して判定する() {
    let t = TestStore::new();
    t.write(&event(1, 1, 1, 1, &[&["expiration", "5000"]]));
    let snapshot = t.store.snapshot().unwrap();
    let record = snapshot.record(1).unwrap().unwrap();
    assert!(!record.is_expired(4999));
    assert!(record.is_expired(5000));
}

#[test]
fn 破損レコードは番号走査を妨げず読み出し時にエラーになる() {
    let t = TestStore::new();
    t.write_many(&[event(1, 1, 1, 1, &[]), event(2, 1, 1, 2, &[])]);
    let t = t.edit(|dir| put_raw(dir, "events", &1u64.to_be_bytes(), b"broken"));
    let snapshot = t.store.snapshot().unwrap();
    assert_eq!(serials(&snapshot, 0..u64::MAX), [1, 2]);
    assert!(matches!(snapshot.record(1), Err(StoreError::Corrupt(_))));
    assert!(snapshot.record(2).unwrap().is_some());
}

#[test]
fn クエリが返却済みのイベントを判別する() {
    let t = TestStore::new();
    let events: Vec<_> = (1..=4u8)
        .map(|n| event(n, n % 2, 1, u64::from(n), &[]))
        .collect();
    t.write_many(&events);
    let filters = vec![
        Filter {
            authors: Some(vec![[1; 32]]),
            limit: Some(1),
            ..Filter::default()
        },
        Filter {
            ids: Some(vec![id(2)]),
            ..Filter::default()
        },
    ];
    let mut query = Query::new(filters, NOW);
    let mut returned = Vec::new();
    let has_returned = |query: &Query| -> Vec<u8> {
        let snapshot = t.store.snapshot().unwrap();
        (1..=4u8)
            .filter(|n| query.has_returned(&snapshot.record(u64::from(*n)).unwrap().unwrap()))
            .collect()
    };
    assert!(has_returned(&query).is_empty());
    let progress = t.store.query_step(&mut query, usize::MAX, |record| {
        returned.push(record.id()[0]);
        std::ops::ControlFlow::Continue(())
    });
    progress.unwrap();
    returned.sort_unstable();
    assert_eq!(returned, [2, 3]);
    assert_eq!(has_returned(&query), returned);
}
