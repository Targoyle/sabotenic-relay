mod common;

use std::ops::ControlFlow;

use common::*;
use sabotenic_proto::{Event, Filter, Id};
use sabotenic_store::Completeness::{Complete, HasMore, Unknown};
use sabotenic_store::{Completeness, Query, Store, StoreError};

fn limit(filter: Filter, limit: u64) -> Filter {
    Filter {
        limit: Some(limit),
        ..filter
    }
}

fn by_kinds(kinds: &[u16]) -> Filter {
    Filter {
        kinds: Some(kinds.to_vec()),
        ..Default::default()
    }
}

fn by_authors(authors: impl IntoIterator<Item = u8>, kinds: Option<u16>) -> Filter {
    Filter {
        authors: Some(authors.into_iter().map(|author| [author; 32]).collect()),
        kinds: kinds.map(|kind| vec![kind]),
        ..Default::default()
    }
}

fn by_ids(ids: impl IntoIterator<Item = u8>) -> Filter {
    Filter {
        ids: Some(ids.into_iter().map(id).collect()),
        ..Default::default()
    }
}

fn answer(t: &TestStore, filters: &[Filter]) -> (Vec<Id>, Completeness) {
    let answers = [1, 3, usize::MAX].map(|budget| {
        let (ids, query) = finished_query(&t.store, filters.to_vec(), NOW, budget);
        (ids, t.store.completeness(&query).unwrap())
    });
    assert_eq!(answers[0], answers[1]);
    assert_eq!(answers[1], answers[2]);
    let [first, ..] = answers;
    first
}

fn completeness(t: &TestStore, filters: &[Filter]) -> Completeness {
    answer(t, filters).1
}

fn five_notes() -> Vec<Event> {
    (1..=5u8)
        .map(|n| event(n, 1, 1, u64::from(n), &[&["t", "x"]]))
        .collect()
}

fn with_expiration(mut ev: Event, at: u64) -> Event {
    ev.tags.push(vec!["expiration".into(), at.to_string()]);
    ev
}

fn mark_as_deleted(t: &TestStore, target: &Event) {
    let request = request_for(9, 1, std::slice::from_ref(target));
    write_in_steps(&t.store, &[request], NOW, 1);
    assert_eq!(t.entries("removing"), 1);
}

fn finish_past_damage(store: &Store, filter: Filter) -> Query {
    let mut query = Query::new(vec![filter], NOW);
    while !query.is_done() {
        let step = store.query_step(&mut query, usize::MAX, |_| ControlFlow::Continue(()));
        assert!(matches!(step, Ok(_) | Err(StoreError::Corrupt(_))));
    }
    query
}

#[test]
fn 一致した件数が_limit_と同じなら完了とし_1_件でも多ければ続きがあるとする() {
    let t = TestStore::new();
    t.write_many(&five_notes());
    for filter in [
        Filter::default(),
        by_kinds(&[1]),
        by_authors([1], None),
        by_authors([1], Some(1)),
        by_authors(1..=8, Some(1)),
        tag_filter(b't', &["x"]),
        tag_filter(b't', &["x", "y"]),
        by_ids(1..=5),
        by_ids(1..=9),
    ] {
        assert_eq!(completeness(&t, std::slice::from_ref(&filter)), Complete);
        for (most, expected) in [(1, HasMore), (4, HasMore), (5, Complete), (6, Complete)] {
            let (ids, got) = answer(&t, &[limit(filter.clone(), most)]);
            assert_eq!(ids.len() as u64, most.min(5));
            assert_eq!(got, expected, "limit {most}、{filter:?}");
        }
    }
}

#[test]
fn 終わっていないクエリは判定しない() {
    let t = TestStore::new();
    t.write_many(&five_notes());
    let mut query = Query::new(vec![limit(Filter::default(), 1), by_kinds(&[1])], NOW);
    let mut steps = 0;
    while !query.is_done() {
        assert_eq!(t.store.completeness(&query).unwrap(), Unknown);
        let step = t
            .store
            .query_step(&mut query, 1, |_| ControlFlow::Continue(()));
        step.unwrap();
        steps += 1;
    }
    assert!(steps > 3);
}

#[test]
fn 読まずに終わるフィルターは_何にも一致しないなら完了とし_limit_が_0_なら判定しない() {
    let t = TestStore::new();
    t.write_many(&five_notes());
    let nothing = by_kinds(&[]);
    let unread = limit(Filter::default(), 0);
    assert_eq!(completeness(&t, &[]), Complete);
    assert_eq!(completeness(&t, std::slice::from_ref(&nothing)), Complete);
    assert_eq!(completeness(&t, &[limit(nothing.clone(), 0)]), Complete);
    assert_eq!(completeness(&t, std::slice::from_ref(&unread)), Unknown);
    let everything = Filter::default();
    let some = limit(Filter::default(), 2);
    for (others, expected) in [(nothing, Complete), (unread, Unknown)] {
        for filters in [
            [everything.clone(), others.clone()],
            [others.clone(), everything.clone()],
        ] {
            assert_eq!(completeness(&t, &filters), expected, "{filters:?}");
        }
        assert_eq!(completeness(&t, &[others, some.clone()]), HasMore);
    }
}

#[test]
fn 次の項目が条件に一致しなければ_その先を読まずに判定をやめる() {
    let t = TestStore::new();
    let mut events = five_notes();
    events[2].tags = vec![vec!["t".into(), "y".into()]];
    t.write_many(&events);
    let filter = Filter {
        kinds: Some(vec![1]),
        authors: Some(vec![[1; 32]]),
        ..tag_filter(b't', &["x"])
    };
    let after = |most| completeness(&t, &[limit(filter.clone(), most)]);
    assert_eq!([after(1), after(2)], [HasMore, Unknown]);
    assert_eq!([after(3), after(4)], [HasMore, Complete]);
}

#[test]
fn 時刻と_id_の先頭が同じ組の途中で止まっても残りを見つける() {
    let t = TestStore::new();
    let events: Vec<Event> = (1..=3u8)
        .map(|last| {
            let mut ev = event(7, 1, 1, 100, &[]);
            ev.id[15] = last;
            ev
        })
        .collect();
    t.write_many(&events);
    let after = |most| completeness(&t, &[limit(by_kinds(&[1]), most)]);
    assert_eq!([after(1), after(2), after(3)], [HasMore, HasMore, Complete]);
}

#[test]
fn 期限切れと削除済みのイベントは残りに数えない() {
    let t = TestStore::new();
    let mut events = five_notes();
    events[1] = with_expiration(events[1].clone(), NOW + 5);
    t.write_many(&events);
    let at = |now, most| {
        let filters = vec![limit(by_kinds(&[1]), most)];
        let (_, query) = finished_query(&t.store, filters, now, usize::MAX);
        t.store.completeness(&query).unwrap()
    };
    assert_eq!([at(NOW, 3), at(NOW, 5)], [HasMore, Complete]);
    assert_eq!([at(NOW + 5, 3), at(NOW + 5, 4)], [Unknown, Complete]);

    mark_as_deleted(&t, &events[2]);
    assert_eq!([at(NOW, 1), at(NOW, 2)], [HasMore, Unknown]);
    assert_eq!([at(NOW, 3), at(NOW, 4)], [HasMore, Complete]);
    t.clean_all(NOW);
    assert_eq!([at(NOW, 2), at(NOW, 4)], [HasMore, Complete]);
}

#[test]
fn 残りが判定の前に削除されたら続きがあるとはしない() {
    for cleans_up in [false, true] {
        let t = TestStore::new();
        let events = five_notes();
        t.write_many(&events);
        let filters = vec![limit(by_kinds(&[1]), 4)];
        let (_, query) = finished_query(&t.store, filters, NOW, usize::MAX);
        assert_eq!(t.store.completeness(&query).unwrap(), HasMore);
        mark_as_deleted(&t, &events[0]);
        if cleans_up {
            t.clean_all(NOW);
        }
        assert_eq!(t.store.completeness(&query).unwrap(), Unknown);
    }
}

#[test]
fn 複数のフィルターでは_すべてが読み終えたときだけ完了とする() {
    let t = TestStore::new();
    let mut events = five_notes();
    events.extend((11..=15u8).map(|n| event(n, 2, 7, u64::from(n), &[])));
    t.write_many(&events);
    let (notes, reactions) = (by_kinds(&[1]), by_kinds(&[7]));
    let both = |a: &Filter, b: &Filter| completeness(&t, &[a.clone(), b.clone()]);
    assert_eq!(both(&notes, &reactions), Complete);
    assert_eq!(both(&limit(notes.clone(), 5), &reactions), Complete);
    assert_eq!(both(&limit(notes.clone(), 4), &reactions), HasMore);
    assert_eq!(both(&notes, &limit(reactions.clone(), 4)), HasMore);
}

#[test]
fn ほかのフィルターが返したイベントは残りに数えない() {
    let t = TestStore::new();
    t.write_many(&five_notes());
    let some = limit(by_kinds(&[1]), 2);
    for filters in [
        [some.clone(), Filter::default()],
        [Filter::default(), some.clone()],
        [some.clone(), by_ids([3])],
        [by_ids([3]), some.clone()],
    ] {
        assert_eq!(completeness(&t, &filters), Unknown, "{filters:?}");
    }
    assert_eq!(completeness(&t, &[some, by_ids([2])]), HasMore);
}

#[test]
fn 先行走査で終わっても従来の方法に切り替わっても判定できる() {
    let followed = |n: u8| event(n, n % 8 + 1, 1, u64::from(n), &[]);
    let other = |n: u8| event(n, 200, 1, u64::from(n), &[]);
    let timeline = by_authors(1..=8, Some(1));
    let recent = Filter {
        since: Some(1),
        ..timeline.clone()
    };

    let t = TestStore::new();
    t.write_many(&[1, 2, 3, 5].map(followed));
    t.write(&other(4));
    let after = |most| completeness(&t, &[limit(timeline.clone(), most)]);
    assert_eq!([after(1), after(2)], [Unknown, HasMore]);
    assert_eq!([after(3), after(4)], [HasMore, Complete]);
    assert_eq!(completeness(&t, std::slice::from_ref(&recent)), Complete);

    let t = TestStore::new();
    t.write_many(&[1, 2, 3].map(followed));
    t.write_many(&(10..=60).map(other).collect::<Vec<_>>());
    let after = |most| completeness(&t, &[limit(timeline.clone(), most)]);
    assert_eq!([after(2), after(3)], [HasMore, Complete]);
    assert_eq!(completeness(&t, &[recent]), Complete);
}

#[test]
fn 破損したレコードを飛ばしたら完了とはしない() {
    let t = TestStore::new();
    t.write_many(&five_notes());
    let t = t.edit(|dir| put_raw(dir, "events", &3u64.to_be_bytes(), b"broken"));
    for filter in [
        Filter::default(),
        by_kinds(&[1]),
        by_authors(1..=8, Some(1)),
        tag_filter(b't', &["x"]),
        by_ids(1..=5),
    ] {
        let after = |most| {
            let query = finish_past_damage(&t.store, limit(filter.clone(), most));
            t.store.completeness(&query)
        };
        assert_eq!(after(1).unwrap(), HasMore);
        assert_eq!(after(3).unwrap(), HasMore);
        assert_eq!(after(4).unwrap(), Unknown);
        assert_eq!(after(5).unwrap(), Unknown);
    }
    let query = finish_past_damage(&t.store, limit(by_kinds(&[1]), 2));
    let next_is_broken = t.store.completeness(&query);
    assert!(matches!(next_is_broken, Err(StoreError::Corrupt(_))));
}

#[test]
fn 破損したインデックス項目を飛ばしたら完了とはしない() {
    let t = TestStore::new();
    t.write_many(&five_notes());
    let short_key = [&(!3u64).to_be_bytes()[..], &[0; 3]].concat();
    let t = t.edit(|dir| put_raw(dir, "by_time", &short_key, &[]));
    let of = |filter| {
        let query = finish_past_damage(&t.store, filter);
        t.store.completeness(&query).unwrap()
    };
    assert_eq!(of(Filter::default()), Unknown);
    assert_eq!(of(limit(Filter::default(), 4)), HasMore);
    assert_eq!(of(by_kinds(&[1])), Complete);
}
