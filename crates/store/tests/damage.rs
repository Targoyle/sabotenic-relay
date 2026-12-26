mod common;

use std::ops::ControlFlow;

use common::*;
use sabotenic_proto::{Event, EventView, Filter, Id};
use sabotenic_store::WriteOutcome::*;
use sabotenic_store::{Completeness, Count, Progress, Query, Store, StoreError};

fn query_with_errors(store: &Store, filter: Filter, budget: usize) -> (Vec<Id>, usize) {
    let mut query = Query::new(vec![filter], NOW);
    let (mut got, mut errors) = (Vec::new(), 0);
    while !query.is_done() {
        let effort = query.effort();
        let result = store.query_step(&mut query, budget, |rec| {
            got.push(*rec.id());
            ControlFlow::Continue(())
        });
        assert!(query.effort() > effort || query.is_done());
        match result {
            Ok(_) => {}
            Err(StoreError::Corrupt(_)) => errors += 1,
            Err(error) => panic!("{error}"),
        }
    }
    (got, errors)
}

fn count_with_errors(store: &Store, filter: Filter, budget: usize) -> (u64, usize) {
    let mut count = Count::new(vec![filter], NOW);
    let mut errors = 0;
    while !count.is_done() {
        match store.count_step(&mut count, budget) {
            Ok(_) => {}
            Err(StoreError::Corrupt(_)) => errors += 1,
            Err(error) => panic!("{error}"),
        }
    }
    (count.total(), errors)
}

fn is_corrupt<T>(result: Result<T, StoreError>) -> bool {
    matches!(result, Err(StoreError::Corrupt(_)))
}

fn three_events() -> Vec<Event> {
    (1..=3u8)
        .map(|n| event(n, 1, 1, u64::from(n), &[&["t", "x"]]))
        .collect()
}

#[test]
fn スキーマバージョンが一致しなければ開けない() {
    let dir = temp_dir();
    drop(open(dir.path()));
    put_raw(dir.path(), "meta", b"schema", &999u32.to_be_bytes());
    let error = Store::open(dir.path(), &options()).unwrap_err();
    assert!(
        matches!(error, StoreError::SchemaVersion { found: 999, .. }),
        "{error}"
    );
    put_raw(dir.path(), "meta", b"schema", b"?");
    assert!(is_corrupt(Store::open(dir.path(), &options())));
}

#[test]
fn 破損レコードはエラーになり次回呼び出しでスキップできる() {
    let t = TestStore::new();
    t.write_many(&three_events());
    let t = t.edit(|dir| put_raw(dir, "events", &2u64.to_be_bytes(), b"broken"));
    assert!(is_corrupt(t.store.verify()));

    let by_tag = tag_filter(b't', &["x"]);
    let filters = [
        Filter::default(),
        by_tag.clone(),
        Filter {
            ids: Some(vec![id(1), id(2), id(3)]),
            ..Default::default()
        },
        Filter {
            authors: Some(vec![[1; 32]]),
            ..by_tag
        },
    ];
    for filter in filters {
        let (got, errors) = query_with_errors(&t.store, filter, usize::MAX);
        assert_eq!(got, [id(3), id(1)]);
        assert_eq!(errors, 1);
    }
}

#[test]
fn 先行走査中の破損もエラーごとに累計コストが増え残りを欠落なく返す() {
    let author = |n| if n % 2 == 1 { 1 } else { 200 };
    let events: Vec<Event> = (1..=6u8)
        .map(|n| event(n, author(n), 1, u64::from(n), &[]))
        .collect();
    let short_key = |created_at: u64| [&[0, 1][..], &(!created_at).to_be_bytes(), &[0; 3]].concat();
    let recent = Filter {
        authors: Some((1..=8).map(|author| [author; 32]).collect()),
        kinds: Some(vec![1]),
        since: Some(1),
        ..Default::default()
    };
    for broken in 1..=6u8 {
        let t = TestStore::new();
        t.write_many(&events);
        let kept = |n: &u8| author(*n) == 1 && *n != broken;
        let expected: Vec<Id> = (1..=6).rev().filter(kept).map(id).collect();
        let t = t.edit(|dir| {
            let serial = u64::from(broken).to_be_bytes();
            put_raw(dir, "events", &serial, b"broken");
        });
        for budget in [1, 2, 3, usize::MAX] {
            let found = query_with_errors(&t.store, recent.clone(), budget);
            assert_eq!(found, (expected.clone(), 1), "{broken} 番のレコード");
        }

        let t = TestStore::new();
        t.write_many(&events);
        let t = t.edit(|dir| put_raw(dir, "by_kind", &short_key(broken.into()), &[]));
        for budget in [1, 2, 3, usize::MAX] {
            let found = query_with_errors(&t.store, recent.clone(), budget);
            assert_eq!(found, (vec![id(5), id(3), id(1)], 1), "{broken} 番の項目");
        }
    }
}

#[test]
fn 索引エントリが破損していても残りを欠落なく返す() {
    let t = TestStore::new();
    t.write_many(&three_events());
    let short_key = [&(!2u64).to_be_bytes()[..], &[0; 3]].concat();
    let by_tag_key = [
        hash_key(&[b"t", b"x"]),
        (!2u64).to_be_bytes().to_vec(),
        vec![0; 16],
    ]
    .concat();
    let first_key = vec![0; 3];
    let t = t.edit(|dir| {
        put_raw(dir, "by_time", &first_key, &[]);
        put_raw(dir, "by_time", &short_key, &[]);
        put_raw(dir, "by_tag", &by_tag_key, &[1, 2, 3]);
    });
    assert!(is_corrupt(t.store.verify()));

    let by_tag_and_kind = Filter {
        kinds: Some(vec![1]),
        ..tag_filter(b't', &["x"])
    };
    for budget in [1, 2, usize::MAX] {
        let (got, errors) = query_with_errors(&t.store, Filter::default(), budget);
        assert_eq!(got, [id(3), id(2), id(1)]);
        assert_eq!(errors, 1, "範囲外のエントリにはアクセスしない");
        let counted = count_with_errors(&t.store, Filter::default(), budget);
        assert_eq!(counted, (3, 1));
        let counted = count_with_errors(&t.store, by_tag_and_kind.clone(), budget);
        assert_eq!(counted, (3, 1));
        let (got, errors) = query_with_errors(&t.store, by_tag_and_kind.clone(), budget);
        assert_eq!(got, [id(3), id(2), id(1)]);
        assert_eq!(errors, 1);
    }
}

#[test]
fn 先読みの途中に破損エントリがあってもエラーは_1_回だけで残りを欠落なく返す() {
    const SOURCES: u8 = 10;
    let value = |n: u8| (n % SOURCES).to_string();
    let events: Vec<Event> = (1..=60u8)
        .map(|n| event(n, 1, 1, u64::from(n), &[&["t", &value(n)]]))
        .collect();
    let of_every_value = Filter {
        kinds: Some(vec![1]),
        tags: vec![tag_condition(
            b't',
            (0..SOURCES).map(|n| value(n).into_bytes()),
        )],
        ..Default::default()
    };
    let newest_first: Vec<Id> = (1..=60).rev().map(id).collect();
    for damaged_at in [59u64, 45, 30, 15, 3] {
        let t = TestStore::new();
        t.write_many(&events);
        let key = [
            hash_key(&[b"t", value(7).as_bytes()]),
            (!damaged_at).to_be_bytes().to_vec(),
            vec![0; 16],
        ]
        .concat();
        let t = t.edit(|dir| put_raw(dir, "by_tag", &key, &[1, 2, 3]));
        for budget in [usize::from(SOURCES), 13, 25, 70, usize::MAX] {
            let (got, errors) = query_with_errors(&t.store, of_every_value.clone(), budget);
            assert_eq!(got, newest_first, "ステップ上限 {budget}");
            assert_eq!(errors, 1, "ステップ上限 {budget}");
        }
    }
}

const RANGES: u8 = 10;

struct IndexRange {
    database: &'static str,
    prefix: Vec<u8>,
    filter: Filter,
}

fn index_ranges() -> Vec<IndexRange> {
    let of_kind_1 = |filter| Filter {
        kinds: Some(vec![1]),
        ..filter
    };
    let by_authors = Filter {
        authors: Some((0..RANGES).map(|author| [author; 32]).collect()),
        ..Default::default()
    };
    let by_topics = Filter {
        tags: vec![tag_condition(b't', (0..RANGES).map(|n| vec![b'0' + n]))],
        ..Default::default()
    };
    let author = vec![1; 16];
    let author_and_kind = [&author[..], &[0, 1]].concat();
    let topic = hash_key(&[b"t", b"1"]);
    [
        ("by_time", vec![], Filter::default()),
        ("by_kind", vec![0, 1], of_kind_1(Filter::default())),
        ("by_author", author.clone(), by_author(1)),
        ("by_author", author, by_authors.clone()),
        (
            "by_author_kind",
            author_and_kind.clone(),
            of_kind_1(by_author(1)),
        ),
        ("by_author_kind", author_and_kind, of_kind_1(by_authors)),
        ("by_tag", topic.clone(), of_kind_1(tag_filter(b't', &["1"]))),
        ("by_tag", topic, of_kind_1(by_topics)),
    ]
    .map(|(database, prefix, filter)| IndexRange {
        database,
        prefix,
        filter,
    })
    .into()
}

fn events_in_every_range() -> Vec<Event> {
    (1..=60u8)
        .map(|n| {
            let topic = (n % RANGES).to_string();
            event(n, n % RANGES, 1, u64::from(n), &[&["t", &topic]])
        })
        .collect()
}

fn results_without_errors(
    t: &TestStore,
    filter: &Filter,
    budget: usize,
) -> (Vec<Id>, u64, u64, u64) {
    let (ids, query) = finished_query(&t.store, vec![filter.clone()], NOW, budget);
    let completeness = t.store.completeness(&query).unwrap();
    assert_eq!(completeness, Completeness::Complete);
    let mut count = Count::new(vec![filter.clone()], NOW);
    while t.store.count_step(&mut count, budget).unwrap() == Progress::More {}
    (ids, query.effort(), count.total(), count.effort())
}

#[test]
fn 範囲の直後にある破損エントリは結果にも処理コストにも影響しない() {
    let events = events_in_every_range();
    let intact = TestStore::new();
    intact.write_many(&events);
    for IndexRange {
        database,
        prefix,
        filter,
    } in index_ranges()
    {
        for since in [None, Some(31)] {
            let filter = Filter {
                since,
                ..filter.clone()
            };
            let oldest = since.unwrap_or(0);
            let last = [&prefix[..], &(!oldest).to_be_bytes(), &[0xff; 16]].concat();
            let mut after = vec![([&last[..], &[0]].concat(), vec![])];
            if let Some(older) = oldest.checked_sub(1) {
                let too_short = [&prefix[..], &(!older).to_be_bytes(), &[0; 3]].concat();
                after.push((too_short, vec![]));
            }
            let mut next_prefix = prefix.clone();
            if let Some(byte) = next_prefix.last_mut() {
                *byte = byte.checked_add(1).unwrap();
                after.push(([&next_prefix[..], &[0; 3]].concat(), vec![]));
                after.push(([&next_prefix[..], &[0; 24]].concat(), vec![1, 2, 3]));
            }
            for entry in after {
                let t = TestStore::new();
                t.write_many(&events);
                let t = t.edit(|dir| put_raw(dir, database, &entry.0, &entry.1));
                for budget in [1, 7, 13, 25, usize::MAX] {
                    assert_eq!(
                        results_without_errors(&t, &filter, budget),
                        results_without_errors(&intact, &filter, budget),
                        "{database}、{entry:?}、ステップ上限 {budget}"
                    );
                }
            }
        }
    }
}

#[test]
fn 範囲の最後にある破損エントリはエラーを_1_回だけ返す() {
    let events = events_in_every_range();
    for IndexRange {
        database,
        prefix,
        filter,
    } in index_ranges()
    {
        for since in [None, Some(31)] {
            let filter = Filter {
                since,
                ..filter.clone()
            };
            let is_probed = since.is_some() && filter.authors.as_ref().is_some_and(|a| a.len() > 1);
            if is_probed {
                continue;
            }
            let mut expected: Vec<&Event> =
                events.iter().filter(|ev| filter.matches(*ev)).collect();
            expected.sort_by_key(|ev| std::cmp::Reverse(ev.created_at));
            let expected: Vec<Id> = expected.iter().map(|ev| ev.id).collect();

            let oldest = !since.unwrap_or(0);
            let too_short = [&prefix[..], &oldest.to_be_bytes(), &[0xff; 15]].concat();
            let t = TestStore::new();
            t.write_many(&events);
            let t = t.edit(|dir| put_raw(dir, database, &too_short, &[]));
            for budget in [1, 7, 13, 25, usize::MAX] {
                let found = query_with_errors(&t.store, filter.clone(), budget);
                assert_eq!(
                    found,
                    (expected.clone(), 1),
                    "{database}、ステップ上限 {budget}"
                );
                let counted = count_with_errors(&t.store, filter.clone(), budget);
                assert_eq!(
                    counted,
                    (expected.len() as u64, 1),
                    "{database}、ステップ上限 {budget}"
                );
            }
        }
    }
}

#[test]
fn 破損エントリが先頭にあってもクリーンアップは進む() {
    let t = TestStore::new();
    let mut events = three_events();
    for ev in &mut events {
        ev.tags.push(vec!["expiration".into(), "1001".into()]);
    }
    events.push(event(4, 1, 1, 4, &[]));
    t.write_many(&events);
    let missing = [1u64.to_be_bytes(), (99u64 << 1 | 1).to_be_bytes()].concat();
    let t = t.edit(|dir| {
        put_raw(dir, "events", &1u64.to_be_bytes(), b"broken");
        put_raw(dir, "by_expiration", &[0; 3], &[]);
        put_raw(dir, "by_expiration", &missing, &[]);
        put_raw(dir, "removing", &[0; 5], &[]);
        put_raw(dir, "removing", &(2u64 << 1 | 1).to_be_bytes(), b"?");
    });
    let cleaned = clean_all(&t.store, 1_001, 2);
    assert_eq!(cleaned.removed, 4);
    assert_eq!(cleaned.damaged, 4);
    assert_eq!(t.entries("removing"), 0);
    assert_eq!(t.entries("by_expiration"), 0);
    assert_eq!(t.entries("events"), 1);
    let visible = query_ids(&t.store, vec![Filter::default()], 1_001, usize::MAX);
    assert_eq!(visible, [id(4)]);
}

#[test]
fn 削除予約のみ残って_id_索引が残存していてもクリーンアップできる() {
    let t = TestStore::new();
    let events = three_events();
    t.write_many(&events);
    let slot = (2u64 << 1).to_be_bytes();
    let t = t.edit(|dir| put_raw(dir, "removing", &slot, &[0; 8]));
    assert_eq!(t.entries("by_id"), 3);
    assert_eq!(t.all(), [id(3), id(1)]);
    let counted = count_with_errors(&t.store, Filter::default(), 1);
    assert_eq!(counted, (2, 0));
    t.verify();
    let cleaned = t.clean_all(NOW);
    assert_eq!((cleaned.removed, cleaned.damaged), (1, 0));
    assert!(!t.store.contains(&id(2)).unwrap());
    assert_eq!(t.write(&events[1]), Stored);
    t.verify();
}

#[test]
fn 破損した削除マーカーに該当する_1_件のみが失敗する() {
    let events = three_events();
    let key = [b"e".to_vec(), hash_key(&[b"e", &id(2), &[1; 32]])].concat();
    for broken in [&b""[..], &[0; 8], &[9; 25]] {
        let t = TestStore::new().edit(|dir| put_raw(dir, "deleted", &key, broken));
        assert!(is_corrupt(t.store.verify()));

        let json = b"{}".as_slice();
        let items = events.iter().map(|ev| (ev, json));
        let write = |skip| t.store.write_batch(items.clone().skip(skip), NOW, BUDGET);
        assert_eq!(write(0).unwrap().outcomes, [Stored]);
        assert!(is_corrupt(write(1)));
        assert_eq!(write(2).unwrap().outcomes, [Stored]);
        assert_eq!(t.all(), [id(3), id(1)]);

        t.write(&request_for(9, 1, &events[1..2]));
        assert_eq!(
            t.write(&events[1]),
            Deleted,
            "削除依頼を再適用すれば削除マーカーが修復される"
        );
        t.verify();
    }
}

#[test]
fn アドレスキーが衝突しても他人のイベントを置換も削除もできない() {
    let t = TestStore::new();
    let mine = event(1, 1, 30023, 100, &[&["d", "x"]]);
    let other_kind = event(2, 2, 30024, 100, &[&["d", "x"]]);
    t.write_many(&[mine.clone(), other_kind.clone()]);
    let address = hash_key(&[b"a", &30023u16.to_be_bytes(), &[2; 32], b"x"]);
    let request = event(
        9,
        2,
        5,
        500,
        &[&["a", &format!("30023:{}:x", hex(&[2; 32]))]],
    );
    let attack = event(3, 2, 30023, 600, &[&["d", "x"]]);
    let mut t = t;
    for serial in [1u64, 2] {
        t = t.edit(|dir| {
            put_raw(
                dir,
                "by_replaceable",
                &address,
                &(serial << 1).to_be_bytes(),
            )
        });
        assert_eq!(t.write(&attack), Superseded);
        t.write(&Event {
            id: id(10 + serial as u8),
            ..request.clone()
        });
        assert!(t.store.contains(&mine.id).unwrap());
        assert!(t.store.contains(&other_kind.id).unwrap());
    }
}

#[test]
fn 削除マーカーのキーが衝突しても他人のイベントを拒否しない() {
    let mark_by_another = [&[0][..], &200u64.to_be_bytes(), &[2; 16]].concat();
    let ev = event(1, 1, 30023, 100, &[&["d", "x"]]);
    let address = hash_key(&[b"a", &30023u16.to_be_bytes(), &[1; 32], b"x"]);
    let t = TestStore::new().edit(|dir| {
        let by_id = hash_key(&[b"e", &ev.id, &[1; 32]]);
        put_raw(
            dir,
            "deleted",
            &[b"e", &by_id[..]].concat(),
            &mark_by_another,
        );
        put_raw(
            dir,
            "deleted",
            &[b"a", &address[..]].concat(),
            &mark_by_another,
        );
        put_raw(dir, "deleted", &[b"e", &address[..]].concat(), b"broken");
    });
    assert_eq!(t.write(&ev), Stored);
    let request = event(
        9,
        1,
        5,
        500,
        &[&["a", &format!("30023:{}:x", hex(&[1; 32]))]],
    );
    t.write(&request);
    assert!(!t.store.contains(&ev.id).unwrap());
    let t = t.edit(|dir| {
        let marks = read_raw(dir, "deleted");
        let kept = marks.iter().filter(|(_, mark)| *mark == mark_by_another);
        assert_eq!(kept.count(), 2, "既存の削除マーカーを上書きしない");
    });
    assert_eq!(t.entries("deleted"), 3);
}

#[test]
fn 末尾のイベントを削除して再オープンしても通し番号を再利用しない() {
    let t = TestStore::new();
    t.write_many(&[
        event(1, 1, 1, 1, &[]),
        event(2, 1, 1, 2, &[&["expiration", "1001"]]),
    ]);
    assert_eq!(t.clean_all(1_001).removed, 1);
    let t = t.reopen();
    t.write(&event(3, 1, 1, 3, &[]));
    t.verify();
    t.edit(|dir| {
        let serials: Vec<_> = read_raw(dir, "events")
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        assert_eq!(serials, [1u64, 3].map(|n| n.to_be_bytes().to_vec()));
    });
}
