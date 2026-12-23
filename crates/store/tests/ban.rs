mod common;

use common::*;
use sabotenic_proto::Event;
use sabotenic_store::WriteOutcome::*;
use sabotenic_store::{StoreError, StoreOptions};

const BANNED: [u8; 32] = [1; 32];
const STEP: usize = 7;

fn notes(count: u32) -> Vec<Event> {
    (0..count)
        .map(|n| numbered(n, 1, 1, u64::from(n), &[]))
        .collect()
}

fn unfinished(t: &TestStore) -> u64 {
    t.store.stats().unwrap().erasing_banned
}

#[test]
fn 公開鍵が署名したイベントを_kind_によらず消し_ほかの公開鍵のイベントは残す() {
    let t = TestStore::new();
    let mut banned = Vec::new();
    let mut others = Vec::new();
    for (n, kind) in [0, 1, 5, 62, 1059, 10002, 30023].into_iter().enumerate() {
        let (n, created_at) = (n as u8 * 2, 100 - n as u64);
        banned.push(event(n + 1, 1, kind, created_at, &[&["d", "x"]]));
        others.push(event(n + 2, 2, kind, created_at, &[&["d", "x"]]));
    }
    others.push(gift_wrap(100, &BANNED, 10));
    others.push(event(101, 2, 1, 9, &[&["p", &hex(&BANNED)]]));
    t.write_many(&[banned.clone(), others.clone()].concat());
    let visible: Vec<_> = others.iter().map(|ev| ev.id).collect();

    assert!(t.store.erase_author(&BANNED, &[]).unwrap());
    assert_only_visible(&t, &banned, &visible);
    assert_eq!(unfinished(&t), 1);
    t.verify();
    assert_eq!(t.clean_all(NOW).removed, banned.len() as u64);
    assert_only_visible(&t, &banned, &visible);
    assert_eq!(unfinished(&t), 0);
    assert_eq!(t.entries("events"), others.len() as u64);
    for marks in ["deleted", "vanished", "vanished_wraps"] {
        assert_eq!(t.entries(marks), 0, "{marks}");
    }
    t.verify();
}

#[test]
fn 先頭_16_バイトだけが同じ公開鍵のイベントは消さない() {
    let t = TestStore::new();
    let mut similar = event(1, 1, 1, 100, &[]);
    similar.pubkey[31] = 9;
    let banned = event(2, 1, 1, 100, &[]);
    t.write_many(&[similar.clone(), banned.clone()]);
    t.store.erase_author(&BANNED, &[]).unwrap();
    assert_eq!(t.all(), [similar.id]);
    t.clean_all(NOW);
    assert_eq!(t.all(), [similar.id]);
    assert!(!t.store.erase_author(&BANNED, &[]).unwrap());
    t.verify();
}

#[test]
fn 保存したものが無ければ何も書かない() {
    let t = TestStore::new();
    t.write(&event(1, 2, 1, 100, &[]));
    assert!(!t.store.erase_author(&BANNED, &[]).unwrap());
    assert!(!t.store.erase_event(&id(9)).unwrap());
    assert_eq!((unfinished(&t), t.entries("removing")), (0, 0));
    assert_eq!(t.all(), [id(1)]);
}

#[test]
fn 大量のイベントも依頼した時点で見えなくなり_1_回の処理量を_budget_に収めて消す() {
    const COUNT: u32 = 500;
    let mut t = TestStore::new();
    let banned = notes(COUNT);
    let other = event(255, 2, 1, 5_000, &[]);
    t.write_many(&banned);
    t.write(&other);
    t.store.erase_author(&BANNED, &[]).unwrap();
    assert_eq!(t.entries("removing"), 0);
    let mut steps = 0;
    loop {
        if steps % 100 == 0 {
            t.verify();
            t = t.reopen();
            assert_only_visible(&t, &banned, &[other.id]);
        }
        assert_eq!(t.all(), [other.id], "{steps} 回目");
        let (events, removing) = (t.entries("events"), t.entries("removing"));
        let cleaned = t.store.clean_up(NOW, STEP).unwrap();
        assert!(events - t.entries("events") <= STEP as u64);
        assert!(t.entries("removing") <= removing + STEP as u64);
        steps += 1;
        if !cleaned.has_backlog {
            break;
        }
    }
    assert!(steps > COUNT as usize / STEP, "{steps} 回");
    assert_eq!((t.entries("events"), unfinished(&t)), (1, 0));
    t.verify();
}

#[test]
fn クリーンアップだけの上限を設けると_書き込みの余りでも_1_回にその分しか消さない() {
    const COUNT: u32 = 100;
    let t = TestStore::with(&StoreOptions {
        max_cleaning_budget: STEP,
        ..options()
    });
    assert_eq!(t.write_many(&notes(COUNT)), [Stored; COUNT as usize]);
    t.store.erase_author(&BANNED, &[]).unwrap();
    let left = || t.entries("events");
    let is_one_step = |before: u64| (before - STEP as u64..=before).contains(&left());
    let before = left();
    assert!(t.store.clean_up(NOW, usize::MAX).unwrap().has_backlog);
    assert!(is_one_step(before));
    let before = left();
    let later = event(255, 2, 1, 5_000, &[]);
    let json = json(&later);
    let written = t.store.write_batch([(&later, &json[..])], NOW, usize::MAX);
    let written = written.unwrap();
    assert_eq!(written.outcomes, [Stored]);
    assert!(written.cleaned.has_backlog);
    assert!(is_one_step(before + 1));
    clean_all(&t.store, NOW, usize::MAX);
    assert_eq!((left(), unfinished(&t)), (1, 0));
    t.verify();
}

#[test]
fn 消した後も消している途中でも_同じイベントを再び保存でき_後から消えない() {
    let events = notes(60);
    for steps in [0, 1, 10, 1_000] {
        let t = TestStore::new();
        t.write_many(&events);
        t.store.erase_author(&BANNED, &[]).unwrap();
        for _ in 0..steps {
            t.store.clean_up(NOW, STEP).unwrap();
        }
        let again: Vec<Event> = events.iter().step_by(3).cloned().collect();
        let newest_first: Vec<_> = again.iter().rev().map(|ev| ev.id).collect();
        assert_eq!(t.write_many(&again), vec![Stored; again.len()]);
        assert_eq!(t.write_many(&again), vec![Duplicate; again.len()]);
        assert_eq!(t.all(), newest_first, "{steps} 回");
        t.verify();
        let t = t.reopen();
        clean_all(&t.store, NOW, STEP);
        assert_eq!(t.all(), newest_first, "{steps} 回");
        assert_eq!(t.entries("events"), again.len() as u64);
        assert_eq!(unfinished(&t), 0);
        t.verify();
    }
}

#[test]
fn 消している途中でもう一度依頼すると_その間に保存したものも消す() {
    let events = notes(60);
    let t = TestStore::new();
    t.write_many(&events);
    t.store.erase_author(&BANNED, &[]).unwrap();
    for _ in 0..10 {
        t.store.clean_up(NOW, STEP).unwrap();
    }
    t.write_many(&events[50..]);
    assert_eq!(t.all().len(), 10);
    assert!(t.store.erase_author(&BANNED, &[]).unwrap());
    assert!(t.all().is_empty());
    clean_all(&t.store, NOW, STEP);
    assert_eq!(t.entries("events"), 0);
    t.verify();
}

#[test]
fn 残すと指定したイベントは消さない() {
    let events = notes(60);
    let other = event(255, 2, 1, 5_000, &[]);
    for budget in [STEP, BUDGET] {
        let t = TestStore::new();
        t.write_many(&events);
        t.write(&other);
        let kept = [events[40].id, other.id, id(99), events[3].id, events[3].id];
        let visible = [other.id, events[40].id, events[3].id];
        assert!(t.store.erase_author(&BANNED, &kept).unwrap());
        assert_eq!(t.all(), visible);
        let t = t.reopen();
        assert_eq!(t.write(&events[40]), Duplicate);
        clean_all(&t.store, NOW, budget);
        assert_eq!(t.all(), visible);
        assert_eq!(t.entries("events"), 3);
        t.verify();
        assert!(!t.store.erase_author(&BANNED, &kept).unwrap());
        assert!(t.store.erase_author(&BANNED, &kept[..1]).unwrap());
        assert_eq!(t.all(), visible[..2]);
    }
}

#[test]
fn 消している途中のイベントは_後から残すと指定しても戻らない() {
    let events = notes(3);
    let t = TestStore::new();
    t.write_many(&events);
    t.store.erase_author(&BANNED, &[]).unwrap();
    t.store.erase_author(&BANNED, &[events[1].id]).unwrap();
    assert!(t.all().is_empty());
    t.clean_all(NOW);
    assert_eq!(t.entries("events"), 0);
    t.verify();
}

#[test]
fn 消している途中の古いバージョンは_置き換えの判定に影響しない() {
    let cases = [(0, true), (0, false), (BUDGET, true), (BUDGET, false)];
    for (budget, stores_older_first) in cases {
        let t = TestStore::new();
        let old = [
            event(1, 1, 10002, 200, &[]),
            event(2, 1, 30023, 200, &[&["d", "x"]]),
        ];
        t.write_many(&old);
        t.store.erase_author(&BANNED, &[]).unwrap();
        t.store.clean_up(NOW, budget).unwrap();
        let older = [
            event(11, 1, 10002, 100, &[]),
            event(12, 1, 30023, 100, &[&["d", "x"]]),
        ];
        if stores_older_first {
            assert_eq!(t.write_many(&older), [Stored; 2]);
            assert_eq!(t.write_many(&old), [Replaced; 2]);
        } else {
            assert_eq!(t.write_many(&old), [Stored; 2]);
            assert_eq!(t.write_many(&older), [Superseded; 2]);
        }
        t.clean_all(NOW);
        assert_eq!(t.all(), [id(1), id(2)]);
        assert_eq!(t.entries("events"), 2);
        t.verify();
    }
}

#[test]
fn 作者による削除と消去の効果は_禁止で消した後も残る() {
    let t = TestStore::new();
    let deleted = event(1, 1, 1, 200, &[]);
    let vanished = event(2, 1, 1, 100, &[]);
    let later = event(3, 1, 1, 300, &[]);
    t.write_many(&[deleted.clone(), vanished.clone(), later.clone()]);
    let deletion = request_for(4, 1, std::slice::from_ref(&deleted));
    let request = event(5, 1, 62, 150, &[]);
    t.write(&deletion);
    assert_eq!(t.vanish(&request, BUDGET).0, Stored);
    t.store.erase_author(&BANNED, &[]).unwrap();
    assert!(t.all().is_empty());
    assert_eq!(t.vanish(&request, 0).0, Stored);
    assert_eq!(t.all(), [request.id]);
    t.clean_all(NOW);
    assert_eq!(t.all(), [request.id]);
    let again = [deleted, vanished, later, deletion];
    assert_eq!(t.write_many(&again), [Deleted, Vanished, Stored, Stored]);
    t.verify();
}

#[test]
fn 本人の消去と禁止による消去が重なっても_どちらも完了する() {
    let events = notes(60);
    let request = event(255, 1, 62, 30, &[]);
    for bans_first in [true, false] {
        let t = TestStore::new();
        t.write_many(&events);
        let ban = || {
            t.store
                .erase_author(&BANNED, &[events[40].id, events[20].id])
        };
        if bans_first {
            assert!(ban().unwrap());
        }
        assert_eq!(t.vanish(&request, 0).0, Stored);
        if !bans_first {
            assert!(ban().unwrap());
        }
        let visible = match bans_first {
            true => vec![events[40].id, request.id],
            false => vec![events[40].id],
        };
        assert_eq!(t.all(), visible);
        clean_all(&t.store, NOW, STEP);
        assert_eq!(t.all(), visible);
        let stats = t.store.stats().unwrap();
        assert_eq!((stats.vanishing, stats.erasing_banned), (0, 0));
        assert_eq!(stats.events, visible.len() as u64);
        let again = [&events[10], &events[50]].map(Clone::clone);
        assert_eq!(t.write_many(&again), [Vanished, Stored]);
        t.verify();
    }
}

#[test]
fn 指定した_id_のイベントだけを消し_再び保存できる() {
    let t = TestStore::new();
    let events = notes(3);
    t.write_many(&events);
    let mut similar = events[1].id;
    similar[31] ^= 1;
    assert!(!t.store.erase_event(&similar).unwrap());
    assert_eq!(t.all().len(), 3);

    assert!(t.store.erase_event(&events[1].id).unwrap());
    let visible = [events[2].id, events[0].id];
    assert_only_visible(&t, &events[1..2], &visible);
    assert!(!t.store.erase_event(&events[1].id).unwrap());
    assert_eq!(t.write(&events[1]), Stored);
    t.clean_all(NOW);
    assert_eq!(t.all().len(), 3);
    assert_eq!((t.entries("events"), t.entries("deleted")), (3, 0));
    t.verify();
}

#[test]
fn 宛先の本人が消去している途中の_gift_wrap_は_禁止しても再投稿を拒否し続ける() {
    let recipient = [3; 32];
    let wrap = gift_wrap(1, &recipient, 50);
    for bans_event in [true, false] {
        let t = TestStore::new();
        t.write(&wrap);
        assert_eq!(t.vanish(&event(2, 3, 62, 100, &[]), 0).0, Stored);
        if bans_event {
            t.store.erase_event(&wrap.id).unwrap();
        } else {
            t.store.erase_author(&wrap.pubkey, &[]).unwrap();
        }
        assert_eq!(t.write(&wrap), Vanished);
        t.clean_all(NOW);
        assert_eq!(t.write(&wrap), Vanished);
        assert_eq!(t.all(), [id(2)]);
        t.verify();
    }
}

#[test]
fn 進み具合が破損していれば_破損として数えて取り除き_イベントは残す() {
    for broken in [&b""[..], &[0; 31], &[0; 33], &[0; 48]] {
        let t = TestStore::new();
        t.write_many(&notes(3));
        let t = t.edit(|dir| {
            put_raw(dir, "erasing_banned", &BANNED, broken);
            put_raw(dir, "erasing_banned", b"short", &[0; 32]);
        });
        assert!(matches!(t.store.verify(), Err(StoreError::Corrupt(_))));
        assert_eq!(t.all().len(), 3);
        assert_eq!(t.clean_all(NOW).damaged, 2);
        assert_eq!((unfinished(&t), t.all().len()), (0, 3));
        t.verify();
    }
}
