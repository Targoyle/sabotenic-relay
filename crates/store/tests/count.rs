mod common;

use common::*;
use sabotenic_proto::{Event, Filter};
use sabotenic_store::WriteOutcome::*;
use sabotenic_store::{Count, Progress};

const BUDGETS: [usize; 6] = [1, 2, 3, 4, 7, usize::MAX];
const EXPIRES_AT: u64 = NOW + 1;

fn count(t: &TestStore, filters: &[Filter], now: u64) -> (u64, u64) {
    let results = BUDGETS.map(|budget| {
        let mut count = Count::new(filters.to_vec(), now);
        while t.store.count_step(&mut count, budget).unwrap() == Progress::More {}
        (count.total(), count.effort())
    });
    assert_eq!(results, [results[0]; BUDGETS.len()], "{filters:?}");
    results[0]
}

fn filters_answered_by_an_index() -> Vec<Filter> {
    let kinds = |kinds: &[u16]| Filter {
        kinds: Some(kinds.to_vec()),
        ..Default::default()
    };
    let by_author = |filter| Filter {
        authors: Some(vec![[1; 32]]),
        ..filter
    };
    let by_two_authors = |filter| Filter {
        authors: Some(vec![[2; 32], [1; 32]]),
        ..filter
    };
    let between = |filter, since, until| Filter {
        since: Some(since),
        until: Some(until),
        ..filter
    };
    let by_tag = |filter: Filter, values: &[&str]| Filter {
        tags: tag_filter(b't', values).tags,
        ..filter
    };
    vec![
        Filter::default(),
        between(Filter::default(), 200, 400),
        kinds(&[1]),
        kinds(&[1, 10_002]),
        between(kinds(&[1]), 200, 300),
        between(kinds(&[1]), 201, 249),
        by_author(Filter::default()),
        by_author(kinds(&[1])),
        by_author(kinds(&[1, 5, 10_002])),
        between(by_author(kinds(&[1])), 250, 300),
        by_two_authors(Filter::default()),
        by_two_authors(kinds(&[1, 7])),
        by_tag(Filter::default(), &["x"]),
        by_tag(Filter::default(), &["x", "y"]),
        by_tag(kinds(&[1]), &["x"]),
        between(by_tag(kinds(&[1]), &["x", "y"]), 100, 250),
    ]
}

#[test]
fn 削除と置き換えと期限切れは_片付けの前でも後でも数えない() {
    let t = TestStore::new();
    let (soon, later) = (EXPIRES_AT.to_string(), (NOW + 1_000).to_string());
    let deleted = event(2, 1, 1, 200, &[&["t", "x"], &["t", "y"]]);
    let replaced = event(7, 1, 10_002, 100, &[&["t", "x"]]);
    let expiring = event(5, 1, 1, 250, &[&["t", "x"], &["expiration", &soon]]);
    let mut visible = vec![
        event(1, 1, 1, 100, &[&["t", "x"], &["t", "y"]]),
        event(3, 1, 1, 250, &[&["t", "y"]]),
        event(4, 2, 1, 300, &[&["t", "x"]]),
        event(6, 1, 1, 250, &[&["t", "x"], &["expiration", &later]]),
        event(8, 1, 10_002, 200, &[&["t", "x"]]),
        event(9, 2, 7, 300, &[&["t", "x"]]),
        request_for(100, 1, std::slice::from_ref(&deleted)),
    ];
    let write = |ev: &Event| {
        let written = t.store.write_batch([(ev, &b"{}"[..])], NOW, 1).unwrap();
        written.outcomes[0]
    };
    assert_eq!([&deleted, &replaced, &expiring].map(write), [Stored; 3]);
    for ev in &visible {
        assert!(write(ev).is_stored());
    }
    assert_eq!(t.store.stats().unwrap().removing, 2);

    let check = |visible: &[Event], now| {
        for filter in filters_answered_by_an_index() {
            let expected = visible.iter().filter(|ev| filter.matches(*ev)).count();
            let (total, _) = count(&t, std::slice::from_ref(&filter), now);
            assert_eq!(total, expected as u64, "{filter:?}");
            let (twice, _) = count(&t, &[filter.clone(), filter], now);
            assert_eq!(twice, total, "同じフィルターを重ねても増えない");
        }
    };
    check(&visible, EXPIRES_AT);
    visible.push(expiring);
    check(&visible, NOW);
    assert_eq!(t.clean_all(NOW).removed, 2);
    check(&visible, NOW);
    visible.pop();
    assert_eq!(t.clean_all(EXPIRES_AT).removed, 1);
    check(&visible, EXPIRES_AT);
    t.verify();
}

#[test]
fn 範囲が重なる公開鍵を並べても_1_件を_2_回数えない() {
    let t = TestStore::new();
    let mut twin = event(2, 1, 1, 101, &[]);
    twin.pubkey[16] = 9;
    t.write_many(&[
        event(1, 1, 1, 100, &[]),
        twin.clone(),
        event(3, 3, 1, 102, &[]),
    ]);
    for kinds in [None, Some(vec![1]), Some(vec![1, 7])] {
        let filter = Filter {
            authors: Some(vec![[3; 32], twin.pubkey, [1; 32]]),
            kinds,
            ..Default::default()
        };
        assert_eq!(count(&t, &[filter], NOW).0, 3);
    }
}

#[test]
fn 索引だけで数える手間は_範囲と項目と数えた件数で決まる() {
    let t = TestStore::new();
    for n in 1..=6u8 {
        t.write(&event(n, 1, 1, u64::from(n), &[&["t", "x"]]));
        t.write(&event(n + 10, 1, 7, u64::from(n), &[&["t", "x"]]));
    }
    let kind_1 = Filter {
        kinds: Some(vec![1]),
        ..Default::default()
    };
    let kind_1_by_tag = Filter {
        kinds: Some(vec![1]),
        ..tag_filter(b't', &["x"])
    };
    assert_eq!(
        count(&t, std::slice::from_ref(&kind_1), NOW),
        (6, 1 + 6 + 6)
    );
    assert_eq!(count(&t, &[kind_1_by_tag], NOW), (6, 1 + 12 + 6));
    assert_eq!(count(&t, &[Filter::default()], NOW), (12, 1 + 12 + 12));

    for n in 1..=3u8 {
        let mut same_place = event(20, 1, 1, 100, &[]);
        same_place.id[15] = n;
        t.write(&same_place);
    }
    assert_eq!(
        count(&t, &[kind_1], NOW),
        (9, 1 + 9 + 9),
        "同じ場所に並ぶ項目があっても、順を決めるために記録を読まない"
    );
}
