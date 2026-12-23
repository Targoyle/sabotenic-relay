mod common;

use common::*;
use sabotenic_proto::{Event, Filter};
use sabotenic_store::WriteOutcome::*;
use sabotenic_store::{Cleaned, StoreOptions};

#[test]
fn 保存したイベントは_id_で見つかる() {
    let t = TestStore::new();
    let ev = event(1, 1, 1, 100, &[]);
    assert!(!t.store.contains(&ev.id).unwrap());
    assert_eq!(t.write(&ev), Stored);
    assert!(t.store.contains(&ev.id).unwrap());
    assert!(!t.store.contains(&id(2)).unwrap());
    assert_eq!(t.all(), [id(1)]);
}

#[test]
fn 同一_id_は重複保存しない() {
    let t = TestStore::new();
    let ev = event(1, 1, 1, 100, &[]);
    assert_eq!(t.write_many(&[ev.clone(), ev.clone()]), [Stored, Duplicate]);
    assert_eq!(t.write(&ev), Duplicate);
    assert_eq!(t.all(), [id(1)]);
    t.verify();
}

#[test]
fn 非保存対象の_kind_は書き込まない() {
    let t = TestStore::new();
    for (n, kind) in [(1, 20000), (2, 29999)] {
        let outcome = t.write(&event(n, 1, kind, 100, &[]));
        assert_eq!(outcome, Ephemeral);
        assert!(outcome.should_broadcast() && !outcome.is_stored());
    }
    assert!(t.all().is_empty());
    assert_eq!(t.write(&event(3, 1, 19999, 100, &[])), Stored);
    assert_eq!(t.write(&event(4, 1, 30000, 100, &[])), Stored);
}

#[test]
fn 置換可能な_kind_は新しいイベントを保持する() {
    for kind in [0, 3, 10000, 19999] {
        let t = TestStore::new();
        assert_eq!(t.write(&event(1, 1, kind, 100, &[])), Stored);
        assert_eq!(t.write(&event(2, 1, kind, 99, &[])), Superseded);
        assert_eq!(t.write(&event(3, 1, kind, 101, &[])), Replaced);
        assert_eq!(t.all(), [id(3)], "kind {kind}");
        assert_eq!(t.write(&event(1, 1, kind, 100, &[])), Superseded);
        assert!(!t.store.contains(&id(1)).unwrap());
        t.verify();
    }
}

#[test]
fn 同一時刻なら_id_が小さいイベントを保持する() {
    for (kind, tags) in [(10002, &[][..]), (30023, &[&["d", "x"][..]][..])] {
        let t = TestStore::new();
        assert_eq!(t.write(&event(5, 1, kind, 100, tags)), Stored);
        assert_eq!(t.write(&event(6, 1, kind, 100, tags)), Superseded);
        assert_eq!(t.write(&event(4, 1, kind, 100, tags)), Replaced);
        assert_eq!(t.all(), [id(4)]);
        t.verify();
    }
}

#[test]
fn 置換は公開鍵と_kind_の組ごとに行う() {
    let t = TestStore::new();
    let outcomes = t.write_many(&[
        event(1, 1, 10002, 100, &[]),
        event(2, 2, 10002, 200, &[]),
        event(3, 1, 10003, 300, &[]),
        event(4, 1, 10002, 400, &[&["d", "x"]]),
    ]);
    assert_eq!(outcomes, [Stored, Stored, Stored, Replaced]);
    assert_eq!(t.all(), [id(4), id(3), id(2)]);
    t.verify();
}

#[test]
fn アドレス可能_kind_は_d_タグ値ごとに保持する() {
    let t = TestStore::new();
    let long = "d".repeat(2_000);
    let longer = format!("{long}d");
    let outcomes = t.write_many(&[
        event(1, 1, 30023, 100, &[&["d", "a"]]),
        event(2, 1, 30023, 101, &[&["d", "ab"]]),
        event(3, 1, 30023, 102, &[&["d", &long]]),
        event(4, 1, 30023, 103, &[&["d", &longer]]),
        event(5, 1, 30024, 104, &[&["d", "a"]]),
        event(6, 2, 30023, 105, &[&["d", "a"]]),
        event(7, 1, 30023, 106, &[&["d", &long]]),
    ]);
    assert_eq!(
        outcomes,
        [Stored, Stored, Stored, Stored, Stored, Stored, Replaced]
    );
    assert_eq!(t.all(), [id(7), id(6), id(5), id(4), id(2), id(1)]);
    t.verify();
}

#[test]
fn 空の_d_タグと_d_タグ無しは同じ組として扱う() {
    let t = TestStore::new();
    let outcomes = t.write_many(&[
        event(1, 1, 30023, 100, &[]),
        event(2, 1, 30023, 101, &[&["d", ""]]),
        event(3, 1, 30023, 102, &[&["d"], &["d", "x"]]),
    ]);
    assert_eq!(outcomes, [Stored, Replaced, Replaced]);
    assert_eq!(t.all(), [id(3)]);
    assert_eq!(
        t.write(&event(4, 1, 30023, 99, &[&["d", "x"]])),
        Stored,
        "`d` が x の組は別"
    );
    t.verify();
}

#[test]
fn 削除依頼は同一著者のイベントのみ削除する() {
    let t = TestStore::new();
    t.write_many(&[event(1, 1, 1, 100, &[]), event(2, 2, 1, 101, &[])]);
    let request = event(
        3,
        1,
        5,
        50,
        &[&["e", &hex(&id(1))], &["e", &hex(&id(2)), "wss://x"]],
    );
    assert_eq!(t.write(&request), Stored);
    assert_eq!(t.all(), [id(2), id(3)]);
    assert!(!t.store.contains(&id(1)).unwrap());
    t.verify();
}

#[test]
fn 削除依頼後に到着した対象イベントを拒否する() {
    let t = TestStore::new();
    let request = event(9, 1, 5, 50, &[&["e", &hex(&id(1))], &["e", &hex(&id(2))]]);
    let outcomes = t.write_many(&[request, event(1, 1, 1, 100, &[]), event(2, 2, 1, 100, &[])]);
    assert_eq!(outcomes, [Stored, Deleted, Stored]);
    assert_eq!(t.all(), [id(2), id(9)]);
}

#[test]
fn 削除依頼自体は別の削除依頼で消えない() {
    let t = TestStore::new();
    let outcomes = t.write_many(&[
        event(1, 1, 5, 100, &[&["e", &hex(&id(7))]]),
        event(2, 1, 5, 101, &[&["e", &hex(&id(1))], &["e", &hex(&id(3))]]),
        event(3, 1, 5, 102, &[]),
        event(7, 1, 1, 100, &[]),
    ]);
    assert_eq!(outcomes, [Stored, Stored, Stored, Deleted]);
    assert_eq!(t.all(), [id(3), id(2), id(1)]);
}

#[test]
fn 消去依頼を対象にした削除依頼は効果が無い() {
    let t = TestStore::new();
    let request = event(1, 1, 62, 100, &[&["relay", "ALL_RELAYS"]]);
    let deletion = event(2, 1, 5, 200, &[&["e", &hex(&id(1))], &["e", &hex(&id(3))]]);
    let later = event(3, 1, 62, 101, &[&["relay", "ALL_RELAYS"]]);
    let outcomes = t.write_many(&[request, deletion, later]);
    assert_eq!(outcomes, [Stored; 3]);
    assert_eq!(t.all(), [id(2), id(3), id(1)]);
    t.verify();
}

#[test]
fn gift_wrap_は宛先か署名者の削除依頼でだけ消える() {
    const SENDER: u8 = 50;
    const RECIPIENT: u8 = 1;
    const ANOTHER: u8 = 2;
    let recipient = hex(&[RECIPIENT; 32]);
    let wrap = event(10, SENDER, 1059, 100, &[&["p", &recipient, "wss://x"]]);
    let to_another = event(11, SENDER + 1, 1059, 100, &[&["p", &hex(&[ANOTHER; 32])]]);
    let mention = event(12, SENDER, 1, 100, &[&["p", &recipient]]);
    let events = [wrap, to_another, mention];
    let kept = |t: &TestStore| -> Vec<u8> {
        let is_kept = |ev: &&Event| t.store.contains(&ev.id).unwrap();
        events.iter().filter(is_kept).map(|ev| ev.id[0]).collect()
    };
    for (requester, expected) in [
        (RECIPIENT, vec![11, 12]),
        (ANOTHER, vec![10, 12]),
        (SENDER, vec![11]),
        (3, vec![10, 11, 12]),
    ] {
        let request = request_for(20, requester, &events);
        let expected_outcomes = events.each_ref().map(|ev| {
            if expected.contains(&ev.id[0]) {
                Stored
            } else {
                Deleted
            }
        });

        let stored_first = TestStore::new();
        stored_first.write_many(&events);
        assert_eq!(stored_first.write(&request), Stored);
        assert_eq!(kept(&stored_first), expected, "依頼者 {requester}");
        stored_first.verify();

        let requested_first = TestStore::new();
        requested_first.write(&request);
        assert_eq!(requested_first.write_many(&events), expected_outcomes);
        assert_eq!(kept(&requested_first), expected, "依頼者 {requester}");
        requested_first.verify();
    }
}

#[test]
fn 宛先が複数ある_gift_wrap_はどの宛先の依頼でも消える() {
    let [first, second] = [1, 2].map(|n| hex(&[n; 32]));
    let wrap = event(10, 50, 1059, 100, &[&["p", &first], &["p", &second]]);
    for requester in [1, 2] {
        let t = TestStore::new();
        t.write(&wrap);
        t.write(&request_for(20, requester, std::slice::from_ref(&wrap)));
        assert!(!t.store.contains(&wrap.id).unwrap());
        assert_eq!(t.write(&wrap), Deleted);

        let t = TestStore::new();
        t.write(&request_for(20, requester, std::slice::from_ref(&wrap)));
        assert_eq!(t.write(&wrap), Deleted);
    }
}

#[test]
fn アドレス指定の削除は依頼時刻以前のイベントに有効() {
    let t = TestStore::new();
    let addr = |d: &str| format!("30023:{}:{d}", hex(&[1; 32]));
    t.write_many(&[
        event(1, 1, 30023, 100, &[&["d", "old"]]),
        event(2, 1, 30023, 101, &[&["d", "same"]]),
        event(3, 1, 30023, 102, &[&["d", "new"]]),
        event(4, 2, 30023, 90, &[&["d", "old"]]),
        event(5, 1, 30024, 90, &[&["d", "old"]]),
    ]);
    let request = event(
        9,
        1,
        5,
        101,
        &[
            &["a", &addr("old")],
            &["a", &addr("same")],
            &["a", &addr("new")],
            &["a", &addr("later")],
        ],
    );
    assert_eq!(t.write(&request), Stored);
    assert_eq!(t.all(), [id(3), id(9), id(4), id(5)]);

    let outcomes = t.write_many(&[
        event(11, 1, 30023, 100, &[&["d", "later"]]),
        event(12, 1, 30023, 101, &[&["d", "later"]]),
        event(13, 1, 30023, 102, &[&["d", "later"]]),
        event(14, 1, 30023, 101, &[&["d", "late"]]),
    ]);
    assert_eq!(outcomes, [Deleted, Deleted, Stored, Stored]);

    t.write(&event(10, 1, 5, 50, &[&["a", &addr("old")]]));
    assert_eq!(
        t.write(&event(15, 1, 30023, 101, &[&["d", "old"]])),
        Deleted
    );
    t.verify();
}

#[test]
fn 置換可能な_kind_もアドレス指定で削除できる() {
    let t = TestStore::new();
    let pk = hex(&[1; 32]);
    t.write_many(&[
        event(1, 1, 10002, 100, &[]),
        event(2, 1, 0, 100, &[]),
        event(3, 1, 1, 100, &[]),
    ]);
    t.write(&event(
        9,
        1,
        5,
        100,
        &[
            &["a", &format!("10002:{pk}:")],
            &["a", &format!("0:{pk}")],
            &["a", &format!("0:{pk}:x")],
            &["a", &format!("1:{pk}:")],
            &["a", "::"],
            &["a"],
            &["e", "xyz"],
            &["e"],
            &[],
        ],
    ));
    assert_eq!(t.all(), [id(2), id(3), id(9)]);
    assert_eq!(t.write(&event(4, 1, 10002, 100, &[])), Deleted);
    assert_eq!(t.write(&event(5, 1, 10002, 101, &[])), Stored);
    t.verify();
}

#[test]
fn 他人のアドレスを指す削除依頼は無効() {
    let t = TestStore::new();
    t.write(&event(1, 1, 30023, 100, &[&["d", "x"]]));
    let addr = format!("30023:{}:x", hex(&[1; 32]));
    t.write(&event(2, 2, 5, 200, &[&["a", &addr]]));
    assert_eq!(t.all(), [id(2), id(1)]);
    assert_eq!(t.write(&event(3, 1, 30023, 150, &[&["d", "x"]])), Replaced);
}

#[test]
fn 新しいイベントを削除した後は古いイベントを受け付ける() {
    let t = TestStore::new();
    let outcomes = t.write_many(&[
        event(1, 1, 10002, 100, &[]),
        event(2, 1, 10002, 200, &[]),
        event(9, 1, 5, 300, &[&["e", &hex(&id(2))]]),
        event(1, 1, 10002, 100, &[]),
    ]);
    assert_eq!(outcomes, [Stored, Replaced, Stored, Stored]);
    assert_eq!(t.all(), [id(9), id(1)]);
    t.verify();
}

#[test]
fn 期限切れイベントを拒否する() {
    let t = TestStore::new();
    let at = |n, expiration: u64| event(n, 1, 1, 100, &[&["expiration", &expiration.to_string()]]);
    assert_eq!(t.write_at(&at(1, 499), 500), Expired);
    assert_eq!(
        t.write_at(&at(2, 500), 500),
        Expired,
        "期限時刻ちょうどは期限切れ扱い"
    );
    assert_eq!(t.write_at(&at(3, 501), 500), Stored);
    let ephemeral = event(4, 1, 20001, 100, &[&["expiration", "499"]]);
    assert_eq!(t.write_at(&ephemeral, 500), Expired);
    let bad = event(5, 1, 1, 100, &[&["expiration", "soon"]]);
    assert_eq!(t.write_at(&bad, 500), Stored);
}

#[test]
fn 期限切れイベントは返却せず期限切れ削除で消える() {
    let t = TestStore::new();
    let mut events: Vec<_> = (1..=5u8)
        .map(|n| {
            let expiration = (500 + u64::from(n)).to_string();
            event(
                n,
                1,
                1,
                u64::from(n),
                &[&["expiration", &expiration], &["t", "x"]],
            )
        })
        .collect();
    events.push(event(6, 1, 1, 6, &[]));
    write_all(&t.store, &events, 500);

    let visible = |now| query_ids(&t.store, vec![Filter::default()], now, usize::MAX);
    assert_eq!(visible(500).len(), 6);
    assert_eq!(visible(503), [id(6), id(5), id(4)]);
    assert_eq!(t.store.count_all(vec![Filter::default()], 503).unwrap(), 3);
    let limited = Filter {
        limit: Some(4),
        ..Default::default()
    };
    assert_eq!(query_ids(&t.store, vec![limited], 502, usize::MAX).len(), 4);

    assert_eq!(t.clean_all(500), Cleaned::default());
    assert_eq!(t.store.stats().unwrap().events, 6);
    assert_eq!(t.clean_all(503).removed, 3);
    assert_eq!(t.store.stats().unwrap().events, 3);
    assert_eq!(t.clean_all(503), Cleaned::default());
    assert_eq!(visible(503), [id(6), id(5), id(4)]);
    assert!(!t.store.contains(&id(1)).unwrap());
    t.verify();
}

#[test]
fn 期限切れの古いイベントは置換を妨げない() {
    for sweep in [false, true] {
        let t = TestStore::new();
        let newer = event(1, 1, 10002, 200, &[&["expiration", "500"]]);
        let older = event(2, 1, 10002, 100, &[]);
        assert_eq!(t.write_at(&newer, 400), Stored);
        assert_eq!(t.write_at(&older, 400), Superseded);
        if sweep {
            assert_eq!(t.clean_all(500).removed, 1);
        }
        assert_eq!(t.write_at(&older, 500), Stored);
        assert_eq!(t.all(), [id(2)]);
        t.verify();
    }
}

#[test]
fn 削除依頼が期限切れで消えても削除効果は残る() {
    let t = TestStore::new();
    let request = event(
        9,
        1,
        5,
        100,
        &[&["e", &hex(&id(1))], &["expiration", "600"]],
    );
    assert_eq!(t.write_at(&request, 500), Stored);
    assert_eq!(t.clean_all(600).removed, 1);
    assert!(t.all().is_empty());
    assert_eq!(t.write_at(&event(1, 1, 1, 50, &[]), 600), Deleted);
}

#[test]
fn 重複タグがあっても削除できる() {
    let t = TestStore::new();
    let ev = event(1, 1, 1, 100, &[&["t", "x"], &["t", "x"], &["T", "x"]]);
    t.write(&ev);
    t.verify();
    assert_eq!(t.query(tag_filter(b't', &["x"])), [id(1)]);
    t.write(&event(2, 1, 5, 100, &[&["e", &hex(&id(1))]]));
    assert!(t.query(tag_filter(b't', &["x"])).is_empty());
    t.verify();
}

#[test]
fn 削除依頼の適用を無効にすれば_依頼は保存するだけで_記録済みのマーカーも適用しない() {
    let without_deletions = StoreOptions {
        apply_deletion_requests: false,
        ..options()
    };
    let deleted_before = event(1, 1, 1, 100, &[]);
    let still_deleted = event(2, 1, 1, 100, &[]);
    let kept = event(3, 1, 1, 100, &[]);
    let t = TestStore::new();
    t.write(&deleted_before);
    let targets = [deleted_before.clone(), still_deleted.clone()];
    assert_eq!(t.write(&request_for(8, 1, &targets)), Stored);
    assert_eq!(t.write(&deleted_before), Deleted);

    let t = t.reopen_with(&without_deletions);
    assert_eq!(t.write(&deleted_before), Stored);
    assert_eq!(t.write(&kept), Stored);
    let ignored = request_for(9, 1, std::slice::from_ref(&kept));
    assert_eq!(t.write(&ignored), Stored);
    assert_eq!(t.write(&ignored), Duplicate);
    assert_eq!(t.query(Filter::default()).len(), 4);
    assert_eq!(t.entries("deleted"), 2);
    t.verify();

    let t = t.reopen();
    assert_eq!(t.write(&still_deleted), Deleted);
    assert_eq!(t.write(&kept), Duplicate);
    assert_eq!(t.write(&deleted_before), Duplicate);
    t.verify();
}

#[test]
fn 期限は保存した時点の設定で決まり_切り替えても変わらない() {
    let without_expirations = StoreOptions {
        apply_expirations: false,
        ..options()
    };
    let expiring = |n| event(n, 1, 1, u64::from(n), &[&["expiration", "500"]]);
    let visible = |t: &TestStore, now| {
        let ids = query_ids(&t.store, vec![Filter::default()], now, usize::MAX);
        let count = t.store.count_all(vec![Filter::default()], now).unwrap();
        assert_eq!(count, ids.len() as u64);
        ids
    };
    let t = TestStore::new();
    assert_eq!(t.write_at(&expiring(1), 500), Expired);
    assert_eq!(t.write_at(&expiring(1), 400), Stored);

    let t = t.reopen_with(&without_expirations);
    assert_eq!(t.write_at(&expiring(2), 400), Stored);
    assert_eq!(visible(&t, 400), [id(2), id(1)]);
    assert_eq!(visible(&t, 500), [id(2)]);
    assert_eq!(t.clean_all(500).removed, 1);
    assert_eq!(t.write_at(&expiring(3), 500), Stored);
    assert_eq!(visible(&t, 500), [id(3), id(2)]);
    t.verify();

    let t = t.reopen();
    assert_eq!(t.clean_all(500), Cleaned::default());
    assert_eq!(visible(&t, 500), [id(3), id(2)]);
    t.verify();
}
