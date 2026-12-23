mod common;

use common::*;
use sabotenic_proto::{Event, EventView, Filter, HyperLogLog, TagFilter};
use sabotenic_store::{Count, Progress, StoreError};

const BUDGETS: [usize; 6] = [1, 2, 3, 7, 50, usize::MAX];
const EXPIRES_AT: u64 = NOW + 1;
const REACTION: u16 = 7;

fn spread_pubkey(n: u8) -> [u8; 32] {
    let mut out = [0; 32];
    for (at, byte) in (0u8..).zip(&mut out) {
        *byte = n
            .wrapping_mul(167)
            .wrapping_add(at.wrapping_mul(59))
            .rotate_left(3)
            >> (at % 5);
    }
    out
}

fn reaction(n: u8, created_at: u64, tags: &[&[&str]]) -> Event {
    Event {
        pubkey: spread_pubkey(n % 40),
        ..event(n, 0, REACTION, created_at, tags)
    }
}

fn finish(t: &TestStore, filters: &[Filter], now: u64, budget: usize) -> (Count, usize) {
    let mut count = Count::new(filters.to_vec(), now);
    let mut steps = 1;
    while t.store.count_step(&mut count, budget).unwrap() == Progress::More {
        steps += 1;
    }
    (count, steps)
}

fn expected_registers(filter: &Filter, events: &[Event]) -> HyperLogLog {
    let mut hll = HyperLogLog::for_filters(std::slice::from_ref(filter)).unwrap();
    for ev in events.iter().filter(|ev| filter.matches(*ev)) {
        hll.add(ev.pubkey());
    }
    hll
}

fn eligible_filters(target: &str) -> Vec<Filter> {
    let by_target = tag_filter(b'e', &[target]);
    let by_target_and = |tag: TagFilter| Filter {
        tags: vec![by_target.tags[0].clone(), tag],
        ..Default::default()
    };
    vec![
        by_target.clone(),
        Filter {
            kinds: Some(vec![REACTION]),
            ..by_target.clone()
        },
        Filter {
            kinds: Some(vec![1, REACTION]),
            since: Some(120),
            until: Some(180),
            limit: Some(3),
            ..by_target.clone()
        },
        Filter {
            authors: Some((0..10).map(spread_pubkey).collect()),
            ..by_target.clone()
        },
        Filter {
            ids: Some((1..=20).map(id).collect()),
            ..by_target.clone()
        },
        by_target_and(tag_condition(b't', [b"x".to_vec()])),
        by_target_and(tag_condition(b't', [b"x".to_vec(), b"y".to_vec()])),
        Filter {
            kinds: Some(vec![]),
            ..by_target.clone()
        },
        tag_filter(b't', &["x"]),
        tag_filter(b't', &["none"]),
    ]
}

#[test]
fn レジスタは数えたイベントの公開鍵だけから決まり分割方法に依存しない() {
    let t = TestStore::new();
    let target = "1".repeat(64);
    let (soon, later) = (EXPIRES_AT.to_string(), (NOW + 1_000).to_string());
    let to_target: &[&str] = &["e", &target];
    let mut visible: Vec<Event> = (1..=90u8)
        .map(|n| {
            let created_at = 100 + u64::from(n);
            match n % 5 {
                0 => reaction(n, created_at, &[to_target, &["t", "x"]]),
                1 => reaction(n, created_at, &[to_target, &["t", "y"]]),
                2 => reaction(n, created_at, &[to_target, &["expiration", &later]]),
                3 => reaction(n, created_at, &[&["t", "x"]]),
                _ => reaction(n, created_at, &[to_target]),
            }
        })
        .collect();
    let deleted = event(101, 201, REACTION, 150, &[to_target, &["t", "x"]]);
    let expiring = event(
        102,
        202,
        REACTION,
        151,
        &[to_target, &["expiration", &soon]],
    );
    let other_kind = event(103, 203, 1, 152, &[to_target]);
    t.write_many(&visible);
    t.write_many(&[deleted.clone(), expiring, other_kind.clone()]);
    t.write(&request_for(104, 201, &[deleted]));
    visible.push(other_kind);

    let check = || {
        for filter in eligible_filters(&target) {
            let expected = expected_registers(&filter, &visible);
            let matching = visible.iter().filter(|ev| filter.matches(*ev)).count();
            let results = BUDGETS.map(|budget| {
                let (count, steps) = finish(&t, std::slice::from_ref(&filter), EXPIRES_AT, budget);
                assert!(steps > 5 || budget > 7 || matching < 10, "{steps} 回");
                assert_eq!(count.total(), matching as u64, "{filter:?}");
                assert_eq!(count.hll(), Some(&expected), "{filter:?}");
                count.effort()
            });
            assert_eq!(results, [results[0]; BUDGETS.len()], "{filter:?}");
        }
    };
    check();
    t.clean_all(EXPIRES_AT);
    check();
}

#[test]
fn 対象外のフィルターでは件数だけを返す() {
    let t = TestStore::new();
    let events: Vec<Event> = (1..=9)
        .map(|n| reaction(n, u64::from(n), &[&["t", "x"]]))
        .collect();
    t.write_many(&events);
    let by_tag = tag_filter(b't', &["x"]);
    let by_kind = Filter {
        kinds: Some(vec![REACTION]),
        ..Default::default()
    };
    for (filters, expected) in [
        (vec![], 0),
        (vec![Filter::default()], 9),
        (vec![by_kind.clone()], 9),
        (vec![tag_filter(b't', &["x", "y"])], 9),
        (vec![by_tag.clone(), by_tag.clone()], 9),
        (vec![by_tag, by_kind], 9),
    ] {
        let (count, _) = finish(&t, &filters, NOW, usize::MAX);
        assert_eq!(
            (count.total(), count.hll()),
            (expected, None),
            "{filters:?}"
        );
    }
}

#[test]
fn 公開鍵を読めないレコードも件数には数えて残りの集計を続ける() {
    let events: Vec<Event> = (1..=5)
        .map(|n| reaction(n, u64::from(n), &[&["t", "x"]]))
        .collect();
    let filter = tag_filter(b't', &["x"]);
    let without_broken = [&events[..2], &events[3..]].concat();
    let expected = expected_registers(&filter, &without_broken);
    assert_ne!(expected, expected_registers(&filter, &events));

    let t = TestStore::new();
    t.write_many(&events);
    let t = t.edit(|dir| put_raw(dir, "events", &3u64.to_be_bytes(), b"broken"));
    for budget in BUDGETS {
        let mut count = Count::new(vec![filter.clone()], NOW);
        let mut errors = 0;
        while !count.is_done() {
            match t.store.count_step(&mut count, budget) {
                Ok(_) => {}
                Err(StoreError::Corrupt(_)) => errors += 1,
                Err(error) => panic!("{error}"),
            }
        }
        assert_eq!((count.total(), errors), (5, 1), "ステップ上限 {budget}");
        assert_eq!(count.hll(), Some(&expected), "ステップ上限 {budget}");
    }
}
