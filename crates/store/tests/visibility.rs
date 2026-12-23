mod common;

use std::cmp::Reverse;
use std::collections::HashSet;
use std::ops::ControlFlow;

use common::*;
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::sample::{Index, select};
use sabotenic_proto::{Event, EventView, Filter, HyperLogLog, Id, KIND_VANISH, Pubkey};
use sabotenic_store::{
    Completeness, Count, Query, ReadRules, Readers, Store, Viewer, WriteOutcome,
};

const ALICE: u8 = 0xa1;
const BOB: u8 = 0xb2;
const CAROL: u8 = 0xc3;
const PEOPLE: [u8; 3] = [ALICE, BOB, CAROL];
const STRANGERS: std::ops::Range<u8> = 100..112;

const NOTE: u16 = 1;
const DIRECT_MESSAGE: u16 = 4;
const APP_DATA: u16 = 78;
const GIFT_WRAP: u16 = 1059;
const ADDRESSABLE_APP_DATA: u16 = 30078;

fn rules() -> ReadRules {
    ReadRules::new([
        (DIRECT_MESSAGE, Readers::AuthorAndTagged),
        (GIFT_WRAP, Readers::AuthorAndTagged),
        (APP_DATA, Readers::Author),
        (ADDRESSABLE_APP_DATA, Readers::Author),
    ])
}

fn viewer(people: &[u8]) -> Viewer {
    let pubkeys: Vec<Pubkey> = people.iter().map(|person| [*person; 32]).collect();
    Viewer::new(rules(), &pubkeys)
}

fn may_read(event: &Event, people: &[u8]) -> bool {
    let is_author = people.iter().any(|person| event.pubkey == [*person; 32]);
    let is_tagged = people.iter().any(|person| {
        let address = vec!["p".to_owned(), hex(&[*person; 32])];
        event.tags.contains(&address)
    });
    match event.kind {
        DIRECT_MESSAGE | GIFT_WRAP => is_author || is_tagged,
        APP_DATA | ADDRESSABLE_APP_DATA => is_author,
        _ => true,
    }
}

#[derive(Debug, PartialEq)]
struct Answer {
    ids: Vec<Id>,
    completeness: Completeness,
    count: u64,
    hll: Option<HyperLogLog>,
}

fn finish(store: &Store, mut query: Query, budget: usize) -> (Vec<Id>, Query) {
    let mut ids = Vec::new();
    while !query.is_done() {
        let step = store.query_step(&mut query, budget, |record| {
            ids.push(*record.id());
            ControlFlow::Continue(())
        });
        step.unwrap();
    }
    (ids, query)
}

fn counted(store: &Store, mut count: Count, budget: usize) -> Count {
    while !count.is_done() {
        store.count_step(&mut count, budget).unwrap();
    }
    count
}

fn answer(store: &Store, filters: &[Filter], viewer: &Viewer, budget: usize) -> Answer {
    let query = Query::for_viewer(filters.to_vec(), NOW, viewer.clone());
    let (ids, query) = finish(store, query, budget);
    let count = Count::for_viewer(filters.to_vec(), NOW, viewer.clone());
    let count = counted(store, count, budget);
    Answer {
        ids,
        completeness: store.completeness(&query).unwrap(),
        count: count.total(),
        hll: count.hll().cloned(),
    }
}

fn registers_of<'a>(
    filters: &[Filter],
    pubkeys: impl IntoIterator<Item = &'a Pubkey>,
) -> Option<HyperLogLog> {
    let mut hll = HyperLogLog::for_filters(filters)?;
    for pubkey in pubkeys {
        hll.add(pubkey);
    }
    Some(hll)
}

fn authors_of(store: &Store, ids: &[Id]) -> Vec<Pubkey> {
    let filter = Filter {
        ids: Some(ids.to_vec()),
        ..Filter::default()
    };
    let mut authors = Vec::new();
    let found = store.query_all(vec![filter], NOW, |record| {
        authors.push(*record.pubkey());
        ControlFlow::Continue(())
    });
    found.unwrap();
    assert_eq!(authors.len(), ids.len());
    authors
}

fn seen_by(store: &Store, people: &[u8], filters: &[Filter]) -> Vec<Id> {
    let at_once = answer(store, filters, &viewer(people), usize::MAX);
    for budget in [1, 2, 5] {
        let in_steps = answer(store, filters, &viewer(people), budget);
        assert_eq!(in_steps, at_once, "ステップ上限 {budget}");
    }
    if filters.iter().all(|filter| filter.limit.is_none()) {
        assert_eq!(at_once.count, at_once.ids.len() as u64);
        let authors = authors_of(store, &at_once.ids);
        assert_eq!(at_once.hll, registers_of(filters, &authors));
    }
    at_once.ids
}

fn ids(numbers: &[u8]) -> Vec<Id> {
    numbers.iter().copied().map(id).collect()
}

fn mixed_store() -> TestStore {
    let (bob, carol) = (hex(&[BOB; 32]), hex(&[CAROL; 32]));
    let to_bob = &["p", &bob[..]][..];
    let to_carol = &["p", &carol[..]][..];
    let topic = &["t", "x"][..];
    let settings = &["d", "settings"][..];
    let t = TestStore::new();
    let outcomes = t.write_many(&[
        event(1, ALICE, NOTE, 110, &[to_bob, topic]),
        event(2, ALICE, DIRECT_MESSAGE, 109, &[to_bob, topic]),
        event(3, ALICE, NOTE, 108, &[]),
        event(4, 90, GIFT_WRAP, 107, &[to_bob]),
        event(5, 91, GIFT_WRAP, 106, &[to_carol, topic]),
        event(6, BOB, APP_DATA, 105, &[to_carol]),
        event(7, ALICE, ADDRESSABLE_APP_DATA, 104, &[settings, topic]),
        event(8, BOB, DIRECT_MESSAGE, 103, &[to_carol, to_bob]),
        event(9, BOB, NOTE, 102, &[topic, settings]),
    ]);
    assert!(outcomes.iter().all(|outcome| outcome.is_stored()));
    t
}

#[test]
fn どの絞り込み方でも読めないイベントを返さず件数にも含めない() {
    let t = mixed_store();
    let people = |people: &[u8]| Some(people.iter().map(|person| [*person; 32]).collect());
    let to_bob = || tag_filter(b'p', &[&hex(&[BOB; 32])]);
    let cases: Vec<(&str, Filter, [&[u8]; 4])> = vec![
        (
            "条件なし",
            Filter::default(),
            [
                &[1, 3, 9],
                &[1, 2, 3, 7, 9],
                &[1, 2, 3, 4, 6, 8, 9],
                &[1, 3, 5, 8, 9],
            ],
        ),
        (
            "ID",
            Filter {
                ids: Some(ids(&[1, 2, 4, 5, 6, 7])),
                ..Filter::default()
            },
            [&[1], &[1, 2, 7], &[1, 2, 4, 6], &[1, 5]],
        ),
        (
            "制限のある kind",
            Filter {
                kinds: Some(vec![
                    DIRECT_MESSAGE,
                    APP_DATA,
                    GIFT_WRAP,
                    ADDRESSABLE_APP_DATA,
                ]),
                ..Filter::default()
            },
            [&[], &[2, 7], &[2, 4, 6, 8], &[5, 8]],
        ),
        (
            "制限の有無が混ざる kind",
            Filter {
                kinds: Some(vec![NOTE, APP_DATA]),
                ..Filter::default()
            },
            [&[1, 3, 9], &[1, 3, 9], &[1, 3, 6, 9], &[1, 3, 9]],
        ),
        (
            "著者",
            Filter {
                authors: people(&[ALICE]),
                ..Filter::default()
            },
            [&[1, 3], &[1, 2, 3, 7], &[1, 2, 3], &[1, 3]],
        ),
        (
            "著者と kind",
            Filter {
                authors: people(&[ALICE, BOB]),
                kinds: Some(vec![DIRECT_MESSAGE, APP_DATA]),
                ..Filter::default()
            },
            [&[], &[2], &[2, 6, 8], &[8]],
        ),
        ("p タグ", to_bob(), [&[1], &[1, 2], &[1, 2, 4, 8], &[1, 8]]),
        (
            "p タグと kind",
            Filter {
                kinds: Some(vec![DIRECT_MESSAGE, GIFT_WRAP]),
                ..to_bob()
            },
            [&[], &[2], &[2, 4, 8], &[8]],
        ),
        (
            "ほかのタグ",
            tag_filter(b't', &["x"]),
            [&[1, 9], &[1, 2, 7, 9], &[1, 2, 9], &[1, 5, 9]],
        ),
        (
            "期間",
            Filter {
                since: Some(104),
                until: Some(107),
                ..Filter::default()
            },
            [&[], &[7], &[4, 6], &[5]],
        ),
    ];
    for (name, filter, expected) in cases {
        let viewers = [&[][..], &[ALICE], &[BOB], &[CAROL]];
        for (people, expected) in viewers.into_iter().zip(expected) {
            let seen = seen_by(&t.store, people, std::slice::from_ref(&filter));
            assert_eq!(seen, ids(expected), "{name} を {people:?} が読む場合");
        }
    }
    let all: Vec<u8> = (1..=9).collect();
    assert_eq!(t.all(), ids(&all));
    assert_eq!(seen_by(&t.store, &PEOPLE, &[Filter::default()]), ids(&all));
}

#[test]
fn 読めないイベントは_limit_に数えない() {
    let t = mixed_store();
    let latest = |limit| Filter {
        limit: Some(limit),
        ..Filter::default()
    };
    assert_eq!(seen_by(&t.store, &[], &[latest(2)]), ids(&[1, 3]));
    assert_eq!(seen_by(&t.store, &[], &[latest(3)]), ids(&[1, 3, 9]));
    assert_eq!(
        seen_by(&t.store, &[CAROL], &[latest(4)]),
        ids(&[1, 3, 5, 8])
    );
}

#[test]
fn 複数のフィルターを組み合わせても読めるイベントは増えない() {
    let t = mixed_store();
    let of_kinds = |kinds: &[u16]| Filter {
        kinds: Some(kinds.to_vec()),
        ..Filter::default()
    };
    let filters = [
        of_kinds(&[NOTE]),
        of_kinds(&[DIRECT_MESSAGE]),
        tag_filter(b't', &["x"]),
        Filter::default(),
    ];
    assert_eq!(seen_by(&t.store, &[], &filters), ids(&[1, 3, 9]));
    assert_eq!(seen_by(&t.store, &[CAROL], &filters), ids(&[1, 3, 9, 8, 5]));
}

#[test]
fn 多数の著者の最新を求める先行走査でも読めないイベントを数えない() {
    let t = TestStore::new();
    let events: Vec<Event> = (0..60)
        .map(|n| {
            let kind = if n % 3 == 0 { NOTE } else { DIRECT_MESSAGE };
            event(n + 1, 100 + n % 12, kind, 200 - u64::from(n), &[])
        })
        .collect();
    t.write_many(&events);
    let latest = |kinds| Filter {
        authors: Some(STRANGERS.map(|author| [author; 32]).collect()),
        kinds,
        limit: Some(10),
        ..Filter::default()
    };
    let notes: Vec<u8> = (0..10).map(|n| n * 3 + 1).collect();
    for kinds in [None, Some(vec![NOTE, DIRECT_MESSAGE])] {
        assert_eq!(seen_by(&t.store, &[], &[latest(kinds)]), ids(&notes));
    }
}

#[test]
fn 読めないイベントが残っていても_続きの有無の判定は変わらない() {
    let bob = hex(&[BOB; 32]);
    let to_bob = &["p", &bob[..]][..];
    let settings = &["d", "settings"][..];
    let public = [
        event(1, ALICE, NOTE, 110, &[settings, to_bob]),
        event(2, ALICE, NOTE, 100, &[settings, to_bob]),
    ];
    let secret = [
        event(3, ALICE, ADDRESSABLE_APP_DATA, 105, &[settings, to_bob]),
        event(4, ALICE, DIRECT_MESSAGE, 104, &[settings, to_bob]),
        event(5, CAROL, ADDRESSABLE_APP_DATA, 90, &[settings, to_bob]),
    ];
    let without_secret = TestStore::new();
    without_secret.write_many(&public);
    let with_secret = TestStore::new();
    with_secret.write_many(&public);
    with_secret.write_many(&secret);
    let by_alice = || Filter {
        authors: Some(vec![[ALICE; 32]]),
        ..Filter::default()
    };
    let by_tag = |name, value: &str| Filter {
        kinds: Some(vec![NOTE]),
        ..tag_filter(name, &[value])
    };
    for limit in 1..=3 {
        for filter in [
            Filter::default(),
            by_alice(),
            tag_filter(b'd', &["settings"]),
            by_tag(b'd', "settings"),
            by_tag(b'p', &hex(&[BOB; 32])),
        ] {
            let filters = [Filter {
                limit: Some(limit),
                ..filter
            }];
            let anonymous = viewer(&[]);
            let expected = answer(&without_secret.store, &filters, &anonymous, usize::MAX);
            let found = answer(&with_secret.store, &filters, &anonymous, usize::MAX);
            assert_eq!(found, expected, "{filters:?}");
        }
    }
    let notes = |limit| {
        let filter = Filter {
            kinds: Some(vec![NOTE]),
            limit: Some(limit),
            ..Filter::default()
        };
        answer(&with_secret.store, &[filter], &viewer(&[]), usize::MAX).completeness
    };
    assert_eq!(notes(1), Completeness::HasMore);
    assert_eq!(notes(2), Completeness::Complete);
}

#[test]
fn 先行走査を続けても打ち切っても_続きの有無の判定は変わらない() {
    let own: Vec<u8> = STRANGERS.take(8).collect();
    let by_own = |n: u8| {
        event(
            n,
            own[usize::from(n) % 8],
            APP_DATA,
            400 - 2 * u64::from(n),
            &[],
        )
    };
    let by_carol = |n: u8| event(n + 100, CAROL, APP_DATA, 399 - 2 * u64::from(n), &[]);
    let readable: Vec<Event> = (0..20).map(by_own).collect();
    let expected = TestStore::new();
    expected.write_many(&readable);
    for hidden in [1, 2, 16, 40] {
        let found = TestStore::new();
        found.write_many(&readable);
        found.write_many(&(0..hidden).map(by_carol).collect::<Vec<_>>());
        for kinds in [None, Some(vec![APP_DATA])] {
            for limit in 1..=20 {
                let filters = [Filter {
                    authors: Some(own.iter().map(|author| [*author; 32]).collect()),
                    kinds: kinds.clone(),
                    limit: Some(limit),
                    ..Filter::default()
                }];
                let [found, expected] = [&found, &expected]
                    .map(|t| answer(&t.store, &filters, &viewer(&own), usize::MAX));
                assert_eq!(found, expected, "{hidden} {filters:?}");
            }
        }
    }
}

#[test]
fn 先行走査から切り替えた後の範囲だけに読めないイベントが並んでも_続きの有無の判定は変わらない() {
    const OUTSIDER: u8 = 250;
    let kinds = 2001..=2040;
    let by_outsider = |n: u8| event(n, OUTSIDER, 2001, 1000 - u64::from(n), &[]);
    let by_listed = |n: u8| event(n + 160, n, 2001, 400 - 2 * u64::from(n), &[]);
    let by_carol = |n: u8| event(n + 200, CAROL, APP_DATA, 399 - 2 * u64::from(n), &[]);
    let readable: Vec<Event> = (0..160)
        .map(by_outsider)
        .chain((0..20).map(by_listed))
        .collect();
    let expected = TestStore::new();
    expected.write_many(&readable);
    for hidden in [1, 2, 10, 40] {
        let found = TestStore::new();
        found.write_many(&readable);
        found.write_many(&(0..hidden).map(by_carol).collect::<Vec<_>>());
        for limit in 1..=21 {
            let filters = [Filter {
                authors: Some((0..200).map(|author| [author; 32]).collect()),
                kinds: Some(kinds.clone().collect()),
                limit: Some(limit),
                ..Filter::default()
            }];
            let [found, expected] = [&found, &expected]
                .map(|t| answer(&t.store, &filters, &viewer(&[ALICE]), usize::MAX));
            assert_eq!(found, expected, "{hidden} {limit}");
        }
    }
}

#[test]
fn 認証すれば読めるイベントがあり得るかはフィルターだけで決まる() {
    let empty = TestStore::new();
    let full = mixed_store();
    let of_kinds = |kinds: &[u16]| Filter {
        kinds: Some(kinds.to_vec()),
        ..Filter::default()
    };
    let to_bob = || Filter {
        kinds: Some(vec![GIFT_WRAP]),
        ..tag_filter(b'p', &[&hex(&[BOB; 32])])
    };
    let nothing = Filter {
        limit: Some(0),
        ..Filter::default()
    };
    let cases: Vec<(Vec<Filter>, &[u8], bool)> = vec![
        (vec![Filter::default()], &[], true),
        (vec![of_kinds(&[NOTE])], &[], false),
        (vec![of_kinds(&[NOTE]), of_kinds(&[APP_DATA])], &[], true),
        (vec![to_bob()], &[BOB], false),
        (vec![to_bob()], &[CAROL], true),
        (vec![nothing], &[], false),
        (vec![], &[], false),
    ];
    for (filters, people, expected) in cases {
        for store in [&empty.store, &full.store] {
            let query = Query::for_viewer(filters.clone(), NOW, viewer(people));
            assert_eq!(query.may_have_withheld(), expected, "{filters:?}");
            let (_, query) = finish(store, query, 3);
            assert_eq!(query.may_have_withheld(), expected, "{filters:?}");
        }
        assert!(!Query::new(filters, NOW).may_have_withheld());
    }
}

#[test]
fn 制限に当たり得ないフィルターの処理コストは規則の有無で変わらない() {
    let t = mixed_store();
    let own_messages = Filter {
        kinds: Some(vec![DIRECT_MESSAGE, GIFT_WRAP]),
        ..tag_filter(b'p', &[&hex(&[BOB; 32])])
    };
    let notes = Filter {
        kinds: Some(vec![NOTE]),
        ..Filter::default()
    };
    let effort_of = |filter: &Filter, viewer: Viewer| {
        let query = Query::for_viewer(vec![filter.clone()], NOW, viewer.clone());
        let count = Count::for_viewer(vec![filter.clone()], NOW, viewer);
        let (_, query) = finish(&t.store, query, usize::MAX);
        (
            query.effort(),
            counted(&t.store, count, usize::MAX).effort(),
        )
    };
    for filter in [notes, own_messages.clone()] {
        let unrestricted = effort_of(&filter, Viewer::default());
        assert_eq!(effort_of(&filter, viewer(&[BOB])), unrestricted);
    }
    let withheld = effort_of(&own_messages, viewer(&[]));
    assert_eq!(withheld.0, effort_of(&own_messages, Viewer::default()).0);
}

#[test]
fn 範囲の_kind_に制限が無ければレコードを読まずに数える() {
    let events = [
        event(1, ALICE, NOTE, 100, &[]),
        event(2, ALICE, DIRECT_MESSAGE, 200, &[]),
        event(3, ALICE, NOTE, 300, &[]),
    ];
    let by_kind = Filter {
        kinds: Some(vec![NOTE, DIRECT_MESSAGE]),
        ..Filter::default()
    };
    let by_author = Filter {
        authors: Some(vec![[ALICE; 32], [BOB; 32]]),
        ..by_kind.clone()
    };
    let broken_after = |serial: u64| {
        let t = TestStore::new();
        t.write_many(&events);
        t.edit(|dir| put_raw(dir, "events", &serial.to_be_bytes(), b"broken"))
    };
    let count = |t: &TestStore, filter: &Filter, people: &[u8]| {
        let mut count = Count::for_viewer(vec![filter.clone()], NOW, viewer(people));
        let result = t.store.count_step(&mut count, usize::MAX);
        result.map(|_| count.total()).ok()
    };

    let with_broken_note = broken_after(1);
    let with_broken_message = broken_after(2);
    for filter in [&by_kind, &by_author] {
        assert_eq!(count(&with_broken_note, filter, &[BOB]), Some(2));
        assert_eq!(count(&with_broken_note, filter, &[ALICE]), Some(3));
        assert_eq!(count(&with_broken_message, filter, &[BOB]), None);
    }
}

#[test]
fn 宛先の多いイベントを確認する処理コストも計上する() {
    let t = TestStore::new();
    let mut crowded = event(1, ALICE, GIFT_WRAP, 100, &[]);
    crowded.tags = (0..1_600)
        .map(|n: u32| vec!["p".to_owned(), format!("{n:064x}")])
        .collect();
    t.write(&crowded);
    let filter = Filter {
        kinds: Some(vec![GIFT_WRAP]),
        ..Filter::default()
    };
    let effort_for = |viewer| {
        let query = Query::for_viewer(vec![filter.clone()], NOW, viewer);
        let (ids, query) = finish(&t.store, query, usize::MAX);
        (ids.len(), query.effort())
    };
    let (found, unrestricted) = effort_for(Viewer::default());
    assert_eq!(found, 1);
    let (found, checked) = effort_for(viewer(&[BOB]));
    assert_eq!(found, 0);
    assert!(checked >= unrestricted + 100, "{checked} {unrestricted}");
}

const KINDS: [u16; 7] = [
    NOTE,
    NOTE,
    DIRECT_MESSAGE,
    GIFT_WRAP,
    APP_DATA,
    ADDRESSABLE_APP_DATA,
    30023,
];
const TIMES: [u64; 5] = [100, 101, 102, 103, 500];

fn authors() -> impl Strategy<Value = u8> {
    prop_oneof![3 => select(PEOPLE.to_vec()), 1 => STRANGERS]
}

fn tags() -> impl Strategy<Value = Vec<(u8, String)>> {
    let tag = prop_oneof![
        4 => authors().prop_map(|person| (b'p', hex(&[person; 32]))),
        2 => select(vec!["a", "b"]).prop_map(|value| (b't', value.to_owned())),
        2 => select(vec!["a", "b"]).prop_map(|value| (b'd', value.to_owned())),
        1 => authors().prop_map(|person| (b'p', hex(&[person; 32]).to_uppercase())),
        1 => authors().prop_map(|person| (b'P', hex(&[person; 32]))),
    ];
    vec(tag, 0..4)
}

fn events() -> impl Strategy<Value = Vec<Event>> {
    let raw = (
        authors(),
        select(KINDS.to_vec()),
        select(TIMES.to_vec()),
        tags(),
    );
    vec(raw, 1..60).prop_map(|raws| {
        let to_event = |(n, (author, kind, created_at, tags)): (usize, (u8, u16, u64, Vec<_>))| {
            let mut event = event(n as u8, author, kind, created_at, &[]);
            event.tags = tags
                .into_iter()
                .map(|(name, value): (u8, String)| vec![char::from(name).to_string(), value])
                .collect();
            event
        };
        raws.into_iter().enumerate().map(to_event).collect()
    })
}

fn readers() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        3 => vec(select(PEOPLE.to_vec()), 0..3),
        1 => Just(STRANGERS.collect()),
    ]
}

type RawFilter = (
    Option<Vec<Index>>,
    Option<Vec<u8>>,
    Option<Vec<u16>>,
    Vec<(u8, String)>,
    (Option<u64>, Option<u64>, Option<u64>),
);

fn raw_filters() -> impl Strategy<Value = Vec<RawFilter>> {
    let times = || prop::option::weighted(0.2, select(TIMES.to_vec()));
    let people = prop_oneof![
        3 => vec(authors(), 1..4),
        1 => Just(STRANGERS.chain(PEOPLE).collect()),
        1 => Just(STRANGERS.collect()),
    ];
    let filter = (
        prop::option::weighted(0.15, vec(any::<Index>(), 1..8)),
        prop::option::weighted(0.4, people),
        prop::option::weighted(0.5, vec(select(KINDS.to_vec()), 1..4)),
        prop_oneof![2 => Just(Vec::new()), 2 => tags()],
        (times(), times(), prop::option::weighted(0.6, 0..8u64)),
    );
    vec(filter, 1..4)
}

fn build_filter(raw: RawFilter, events: &[Event]) -> Filter {
    let (ids, authors, kinds, tags, (since, until, limit)) = raw;
    let mut conditions = Vec::new();
    for name in *b"ptd" {
        let values = tags.iter().filter(|(of, _)| *of == name);
        let values: Vec<Vec<u8>> = values
            .map(|(_, value)| value.clone().into_bytes())
            .collect();
        if !values.is_empty() {
            conditions.push(tag_condition(name, values));
        }
    }
    Filter {
        ids: ids.map(|ids| ids.iter().map(|n| n.get(events).id).collect()),
        authors: authors.map(|all| all.into_iter().map(|person| [person; 32]).collect()),
        kinds,
        tags: conditions,
        since,
        until,
        limit,
        search: None,
    }
}

fn expected_ids(events: &[&Event], filters: &[Filter]) -> Vec<Id> {
    let mut seen = HashSet::new();
    let mut ids = Vec::new();
    for filter in filters {
        let mut found: Vec<&Event> = events
            .iter()
            .copied()
            .filter(|event| filter.matches(*event))
            .collect();
        found.sort_by_key(|event| (Reverse(event.created_at), event.id));
        found.truncate(filter.limit.map_or(usize::MAX, |limit| limit as usize));
        ids.extend(
            found
                .iter()
                .map(|event| event.id)
                .filter(|id| seen.insert(*id)),
        );
    }
    ids
}

proptest! {
    #![proptest_config(ProptestConfig {
        failure_persistence: None,
        ..ProptestConfig::with_cases(512)
    })]

    #[test]
    fn 読めないイベントを保存していないデータベースと見分けがつかない(
        events in events(),
        raw in raw_filters(),
        people in readers(),
        budget in 1..40usize,
    ) {
        let filters: Vec<Filter> = raw
            .into_iter()
            .map(|raw| build_filter(raw, &events))
            .collect();
        let everything = TestStore::new();
        let outcomes = everything.write_many(&events);
        prop_assert!(outcomes.iter().any(|outcome| outcome.is_stored()));
        let kept: HashSet<Id> = everything.all().into_iter().collect();
        let readable: Vec<Event> = events
            .iter()
            .filter(|event| may_read(event, &people))
            .cloned()
            .collect();
        let only_readable = TestStore::new();
        only_readable.write_many(&readable);

        let found = answer(&everything.store, &filters, &viewer(&people), budget);
        let expected = answer(&only_readable.store, &filters, &viewer(&people), usize::MAX);
        prop_assert_eq!(&found, &expected);

        let readable: Vec<&Event> = readable
            .iter()
            .filter(|event| kept.contains(&event.id))
            .collect();
        prop_assert_eq!(found.ids, expected_ids(&readable, &filters));
        let matched: Vec<&&Event> = readable
            .iter()
            .filter(|event| filters.iter().any(|filter| filter.matches(**event)))
            .collect();
        prop_assert_eq!(found.count, matched.len() as u64);
        let authors = matched.iter().map(|event| &event.pubkey);
        prop_assert_eq!(found.hll, registers_of(&filters, authors));
    }

    #[test]
    fn 消去の途中と完了後とで_どの公開鍵で認証しても見え方が変わらない(
        events in events(),
        raw in raw_filters(),
        people in vec(select(PEOPLE.to_vec()), 0..3),
        (asker, until) in (select(PEOPLE.to_vec()), select(TIMES.to_vec())),
        budget in 1..40usize,
    ) {
        let filters: Vec<Filter> = raw
            .into_iter()
            .map(|raw| build_filter(raw, &events))
            .collect();
        let t = TestStore::new();
        t.write_many(&events);
        let request = event(250, asker, KIND_VANISH, until, &[&["relay", "ALL_RELAYS"]]);
        prop_assert_eq!(t.vanish(&request, 0).0, WriteOutcome::Stored);
        prop_assert_eq!(t.store.stats().unwrap().vanishing, 1);
        let unfinished = answer(&t.store, &filters, &viewer(&people), budget);
        t.clean_all(NOW);
        prop_assert_eq!(t.store.stats().unwrap().vanishing, 0);
        let finished = answer(&t.store, &filters, &viewer(&people), budget);

        if unfinished.completeness != Completeness::Unknown {
            prop_assert_eq!(unfinished.completeness, finished.completeness);
        }
        prop_assert_eq!(unfinished.ids, finished.ids);
        prop_assert_eq!(unfinished.count, finished.count);
        prop_assert_eq!(unfinished.hll, finished.hll);
    }
}
