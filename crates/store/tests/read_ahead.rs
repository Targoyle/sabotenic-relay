mod common;

use std::cmp::Reverse;
use std::collections::HashSet;
use std::ops::ControlFlow;

use common::*;
use proptest::collection::vec;
use proptest::prelude::*;
use sabotenic_proto::{Event, EventView, Filter, Id};
use sabotenic_store::{Completeness, Progress, Query};

const TOPICS: u8 = 24;
const EXPIRES_AT: u64 = 2_000;

fn topic(n: u8) -> String {
    format!("topic{}", n % TOPICS)
}

fn topics(count: u8) -> Vec<Vec<u8>> {
    (0..count).map(|n| topic(n).into_bytes()).collect()
}

fn notes(raw: &[(u8, u8, u64, u8)]) -> Vec<Event> {
    raw.iter()
        .zip(1..)
        .map(|((first, second, created_at, id_head), n)| {
            let tags = [topic(*first), topic(*second)];
            let kind = if n % 5 == 0 { 7 } else { 1 };
            let mut ev = event(n, *first, kind, *created_at, &[]);
            ev.tags = tags.map(|value| vec!["t".to_owned(), value]).to_vec();
            ev.id = [*id_head; 32];
            ev.id[8] = n;
            ev
        })
        .collect()
}

fn filters(count: u8, base: &Filter) -> [Filter; 3] {
    let by_topic = Filter {
        tags: vec![tag_condition(b't', topics(count))],
        ..base.clone()
    };
    let by_author = Filter {
        authors: Some((0..count).map(|n| [n; 32]).collect()),
        kinds: Some(vec![1, 7]),
        ..base.clone()
    };
    let by_topic_and_kind = Filter {
        kinds: Some(vec![1]),
        ..by_topic.clone()
    };
    [by_topic, by_author, by_topic_and_kind]
}

fn newest_first(events: &[Event], filter: &Filter) -> Vec<Id> {
    let mut matching: Vec<&Event> = events.iter().filter(|ev| filter.matches(*ev)).collect();
    matching.sort_by_key(|ev| (Reverse(ev.created_at), ev.id));
    let limit = filter.limit.map_or(usize::MAX, |limit| limit as usize);
    matching.iter().take(limit).map(|ev| ev.id).collect()
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 256,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn 範囲が多いクエリはどこで区切っても同じ結果を返す(
        raw in vec((0..TOPICS, 0..TOPICS, 0..40u64, 0..3u8), 1..200),
        count in 6..=TOPICS,
        limit in prop::option::weighted(0.7, 1..150u64),
        since in prop::option::weighted(0.5, 0..40u64),
        until in prop::option::weighted(0.3, 0..40u64),
        budget in 1..80usize,
        events_per_slice in 1..40usize,
    ) {
        let events = notes(&raw);
        let t = TestStore::new();
        t.write_many(&events);
        let base = Filter { since, until, limit, ..Default::default() };
        for filter in filters(count, &base) {
            let mut query = Query::new(vec![filter.clone()], NOW);
            let mut got = Vec::new();
            let mut progress = Progress::More;
            while progress == Progress::More {
                let mut in_slice = 0;
                let step = t.store.query_step(&mut query, budget, |rec| {
                    got.push(*rec.id());
                    in_slice += 1;
                    if in_slice < events_per_slice {
                        ControlFlow::Continue(())
                    } else {
                        ControlFlow::Break(())
                    }
                });
                progress = step.unwrap();
            }
            let expected = newest_first(&events, &filter);
            prop_assert_eq!(&got, &expected, "{:?}", &filter);

            let without_limit = Filter { limit: None, ..filter };
            let is_everything = newest_first(&events, &without_limit).len() == expected.len();
            match t.store.completeness(&query).unwrap() {
                Completeness::Complete => prop_assert!(is_everything),
                Completeness::HasMore => prop_assert!(!is_everything),
                Completeness::Unknown => prop_assert!(limit.is_some()),
            }
        }
    }

    #[test]
    fn 先読みした項目が削除されて保存し直されても重複せずほかの項目は欠落しない(
        raw in vec((0..TOPICS, 0..TOPICS, 0..40u64, 0..3u8), 30..120),
        budget in 8..60usize,
    ) {
        let mut events = notes(&raw);
        for (n, ev) in events.iter_mut().enumerate() {
            let expiration = EXPIRES_AT + n as u64 % 12;
            ev.tags.push(vec!["expiration".to_owned(), expiration.to_string()]);
        }
        for filter in filters(TOPICS, &Filter::default()) {
            let t = TestStore::new();
            t.write_many(&events);
            let mut rewritten: Vec<Event> = Vec::new();
            let mut query = Query::new(vec![filter.clone()], NOW);
            let mut got = Vec::new();
            for expired_at in EXPIRES_AT.. {
                let step = t.store.query_step(&mut query, budget, |rec| {
                    got.push(*rec.id());
                    ControlFlow::Continue(())
                });
                if step.unwrap() == Progress::Done {
                    break;
                }
                if expired_at < EXPIRES_AT + 6 {
                    t.clean_all(expired_at);
                    let is_removed = |ev: &&Event| ev.tags[2][1] == expired_at.to_string();
                    rewritten.extend(events.iter().filter(is_removed).cloned());
                    for ev in &rewritten {
                        t.write(ev);
                    }
                }
            }
            let distinct: HashSet<Id> = got.iter().copied().collect();
            prop_assert_eq!(distinct.len(), got.len());
            for id in newest_first(&events, &filter) {
                let is_rewritten = rewritten.iter().any(|ev| ev.id == id);
                prop_assert!(distinct.contains(&id) || is_rewritten);
            }
        }
    }
}
