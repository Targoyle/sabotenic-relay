mod common;

use std::cmp::Reverse;
use std::collections::HashSet;
use std::ops::{ControlFlow, RangeInclusive};

use common::*;
use sabotenic_proto::{Event, EventView, Filter, Id};
use sabotenic_store::WriteOutcome::*;
use sabotenic_store::{Count, Progress, Query};

const BUDGETS: [usize; 7] = [1, 2, 3, 4, 7, 20, usize::MAX];
const STRANGER: u8 = 200;
const KIND: u16 = 1;
const REPLACEABLE_KIND: u16 = 10_002;

fn followed(authors: RangeInclusive<u8>, kinds: &[u16]) -> Filter {
    Filter {
        authors: Some(authors.map(|author| [author; 32]).collect()),
        kinds: (!kinds.is_empty()).then(|| kinds.to_vec()),
        ..Default::default()
    }
}

fn since(filter: Filter, since: u64) -> Filter {
    Filter {
        since: Some(since),
        ..filter
    }
}

fn limit(filter: Filter, limit: u64) -> Filter {
    Filter {
        limit: Some(limit),
        ..filter
    }
}

fn timeline(entries: impl IntoIterator<Item = (u64, u8)>) -> Vec<Event> {
    let entries = entries.into_iter().zip(1..);
    entries
        .map(|((created_at, author), n)| event(n, author, KIND, created_at, &[]))
        .collect()
}

fn order(ev: &Event) -> (Reverse<u64>, Id) {
    (Reverse(ev.created_at), ev.id)
}

fn brute_force(events: &[Event], filters: &[Filter], now: u64) -> Vec<Id> {
    let mut events: Vec<&Event> = events
        .iter()
        .filter(|ev| ev.expiration().is_none_or(|at| at > now))
        .collect();
    events.sort_by_key(|ev| order(ev));
    let mut seen = HashSet::new();
    let select = |filter: &Filter| -> Vec<Id> {
        let most = filter.limit.map_or(usize::MAX, |n| n as usize);
        let found = events.iter().filter(|ev| filter.matches(**ev));
        found.take(most).map(|ev| ev.id).collect()
    };
    let found = filters.iter().flat_map(select);
    found.filter(|id| seen.insert(*id)).collect()
}

fn effort_at(t: &TestStore, visible: &[Event], filters: &[Filter], now: u64) -> u64 {
    let expected = brute_force(visible, filters, now);
    let efforts = BUDGETS.map(|budget| {
        let mut query = Query::new(filters.to_vec(), now);
        let mut got = Vec::new();
        while !query.is_done() {
            let step = t.store.query_step(&mut query, budget, |rec| {
                got.push(*rec.id());
                ControlFlow::Continue(())
            });
            step.unwrap();
        }
        assert_eq!(got, expected, "ステップ上限 {budget}、{filters:?}");
        query.effort()
    });
    assert_eq!(efforts, [efforts[0]; BUDGETS.len()], "{filters:?}");
    efforts[0]
}

fn effort(events: &[Event], filter: Filter) -> u64 {
    let t = TestStore::new();
    t.write_many(events);
    effort_at(&t, events, &[filter], NOW)
}

fn cost_of_probing(examined: u64, by_followed: u64) -> u64 {
    let opened = 1;
    opened + examined / 2 + by_followed
}

fn ranges_opened(filter: &Filter) -> usize {
    let t = TestStore::new();
    let mut query = Query::new(vec![filter.clone()], NOW);
    let progress = t
        .store
        .query_step(&mut query, usize::MAX, |_| unreachable!());
    assert_eq!(progress.unwrap(), Progress::Done);
    query.effort() as usize
}

#[test]
fn 先行走査は範囲数と_kind_数と期間と件数の条件をすべて満たすときだけ使う() {
    let kinds: Vec<u16> = (0..20).collect();
    let recent = |authors, kinds: &[u16]| since(followed(1..=authors, kinds), 1);

    assert_eq!(ranges_opened(&recent(7, &[KIND])), 7);
    assert_eq!(ranges_opened(&recent(8, &[KIND])), 1);
    assert_eq!(ranges_opened(&recent(7, &[])), 7);
    assert_eq!(ranges_opened(&recent(8, &[])), 1);

    assert_eq!(ranges_opened(&recent(3, &kinds[..5])), 15);
    assert_eq!(ranges_opened(&recent(4, &kinds[..5])), 5);
    let repeated = [1, 2, 1, 2, 1, 2, 1, 2];
    assert_eq!(ranges_opened(&recent(4, &repeated)), 2);
    assert_eq!(ranges_opened(&recent(3, &repeated)), 6);

    let ten = || followed(1..=10, &[KIND]);
    assert_eq!(ranges_opened(&ten()), 10);
    assert_eq!(ranges_opened(&limit(ten(), 20)), 1);
    assert_eq!(ranges_opened(&limit(ten(), 21)), 10);
    assert_eq!(ranges_opened(&limit(ten(), u64::MAX)), 10);
    assert_eq!(ranges_opened(&since(limit(ten(), 21), 0)), 1);
    let until = Filter {
        until: Some(NOW),
        ..ten()
    };
    assert_eq!(ranges_opened(&until), 10);

    let with_tag = Filter {
        tags: tag_filter(b't', &["x"]).tags,
        ..recent(10, &[KIND])
    };
    assert_eq!(ranges_opened(&with_tag), 1);
    let only_tags = Filter {
        authors: None,
        ..with_tag
    };
    assert_eq!(ranges_opened(&only_tags), 1);
    let by_ids = Filter {
        ids: Some((1..=9).map(id).collect()),
        ..recent(10, &[KIND])
    };
    assert_eq!(ranges_opened(&by_ids), 9);
}

#[test]
fn 先行走査の有無で事前計算の範囲数は変わらず件数集計は先行走査を使わない() {
    let filter = since(followed(1..=10, &[1, 7]), 1);
    let filters = std::slice::from_ref(&filter);
    assert_eq!(ranges_opened(&filter), 2);
    assert_eq!(Query::sources_needed(filters), 20);
    assert_eq!(Count::sources_needed(filters), 20);

    let t = TestStore::new();
    for filters in [vec![filter.clone()], vec![filter.clone(); 2]] {
        let opened = 20 * filters.len() as u64;
        let mut count = Count::new(filters, NOW);
        t.store.count_step(&mut count, usize::MAX).unwrap();
        assert_eq!(count.effort(), opened);
    }

    let events = timeline((1..=30).map(|n| (n, n as u8 % 15)));
    t.write_many(&events);
    let expected = brute_force(&events, filters, NOW).len() as u64;
    assert_eq!(t.store.count_all(vec![filter], NOW).unwrap(), expected);
}

#[test]
fn 件数の上限に達すれば著者ごとの範囲を開かずに完了する() {
    let events = timeline((1..=60).map(|n| (n, if n % 2 == 0 { 3 } else { STRANGER })));
    let expected = cost_of_probing(5, 3);
    let latest_3 = limit(followed(1..=20, &[KIND]), 3);
    assert_eq!(effort(&events, latest_3.clone()), expected);
    assert_eq!(effort(&events, since(latest_3, 10)), expected);

    let before_31 = Filter {
        until: Some(30),
        ..limit(followed(1..=20, &[KIND]), 3)
    };
    assert_eq!(effort(&events, before_31), expected);
}

#[test]
fn 期間内の候補を読み切れば著者ごとの範囲を開かずに完了する() {
    let events = timeline((1..=60).map(|n| (n, if n % 3 == 0 { 3 } else { STRANGER })));
    let last_6 = since(followed(1..=20, &[KIND]), 55);
    assert_eq!(effort(&events, last_6.clone()), cost_of_probing(6, 2));
    assert_eq!(effort(&events, limit(last_6, 100)), cost_of_probing(6, 2));
    let nobody = since(followed(21..=40, &[KIND]), 55);
    assert_eq!(effort(&events, nobody), cost_of_probing(6, 0));
}

#[test]
fn 上限件数ちょうどで候補が尽きれば従来の方法に切り替えない() {
    let events = timeline((1..=16).map(|n| (n * 10, n as u8)));
    let all = since(followed(1..=8, &[KIND]), 10);
    assert_eq!(effort(&events, all), cost_of_probing(16, 8));
}

#[test]
fn 見込みがあっても上限件数に達したら従来の方法で続きを返す() {
    let spread = (0..12).map(|n| (1_000 - 85 * n, n as u8));
    let crowded = (1..=60).map(|n| (n, n as u8 % 16));
    let events = timeline(spread.chain(crowded));
    let filter = since(followed(1..=8, &[KIND]), 1);
    let found = brute_force(&events, std::slice::from_ref(&filter), NOW);
    let examined = 16;
    let mut newest_first: Vec<&Event> = events.iter().collect();
    newest_first.sort_by_key(|ev| order(ev));
    let found_by_probe = newest_first[..examined]
        .iter()
        .filter(|ev| found.contains(&ev.id));
    let found_by_probe = found_by_probe.count();
    let found_later = found.len() - found_by_probe;
    assert!(found_later > 20 && found_by_probe > 0);
    let probing = cost_of_probing(examined as u64, found_by_probe as u64);
    let expected = probing + 8 + 2 * found_later as u64;
    assert_eq!(effort(&events, filter.clone()), expected);

    for most in 1..=found.len() as u64 {
        effort(&events, limit(filter.clone(), most));
    }
}

#[test]
fn limit_が大きく一致が無いフィルターは_16_件で従来の方法に切り替わる() {
    let author = |created_at| if created_at % 20 == 3 { 3 } else { STRANGER };
    let events = timeline((941..=1_000).map(|created_at| (created_at, author(created_at))));
    let authors = || followed(1..=40, &[KIND]);
    let nobody = || followed(41..=80, &[KIND]);
    let by_switching_after_16 = |found_later: u64| cost_of_probing(16, 0) + 40 + 2 * found_later;

    assert_eq!(
        effort(&events, limit(authors(), 80)),
        by_switching_after_16(3)
    );
    assert_eq!(
        effort(&events, since(authors(), 1)),
        by_switching_after_16(3)
    );
    let both = since(limit(nobody(), 80), 1);
    assert_eq!(effort(&events, both), by_switching_after_16(0));
    assert_eq!(
        effort(&events, limit(nobody(), 9)),
        by_switching_after_16(0)
    );
}

#[test]
fn limit_が小さいフィルターは一致が_0_件でも_16_件では切り替わらない() {
    let author = |created_at| if created_at <= 40 { 3 } else { STRANGER };
    let events = timeline((1..=60).map(|created_at| (created_at, author(created_at))));
    let latest_3 = limit(followed(1..=40, &[KIND]), 3);
    assert_eq!(effort(&events, latest_3), cost_of_probing(23, 3));

    let nobody = |most| limit(followed(41..=80, &[KIND]), most);
    assert_eq!(effort(&events, nobody(8)), cost_of_probing(32, 0) + 40);
    assert_eq!(effort(&events, nobody(1)), cost_of_probing(60, 0));
}

#[test]
fn 件数の見込みがあれば最初の判定の後も先行走査を続けて完了する() {
    let events = timeline((1..=60).map(|n| (n, if n % 2 == 0 { 3 } else { STRANGER })));
    let latest_15 = limit(followed(1..=20, &[KIND]), 15);
    assert_eq!(effort(&events, latest_15), cost_of_probing(29, 15));
}

#[test]
fn 期間の見込みがあれば最初の判定の後も先行走査を続けて読み切る() {
    let events = timeline((1..=60).map(|n| (n, STRANGER)));
    let last_35 = since(followed(1..=20, &[KIND]), 26);
    assert_eq!(effort(&events, last_35.clone()), cost_of_probing(35, 0));
    assert_eq!(effort(&events, limit(last_35, 5)), cost_of_probing(35, 0));
}

#[test]
fn 先行走査の候補は_2_件で_1_を計上し一覧にある著者の候補は_1_件ごとに_1_を加算する() {
    for candidates in 0..=9 {
        let recent = since(followed(1..=20, &[KIND]), 1);
        let by = |author| timeline((1..=candidates).map(|n| (n, author)));
        assert_eq!(effort(&by(STRANGER), recent.clone()), 1 + candidates / 2);
        assert_eq!(effort(&by(3), recent), 1 + candidates / 2 + candidates);
    }
}

#[test]
fn 先行走査が計上なしで進むのは_1_件までで_budget_が_1_でも_1_ステップに_2_件で止まる() {
    let t = TestStore::new();
    t.write_many(&timeline((1..=10).map(|n| (n, STRANGER))));
    let mut query = Query::new(vec![since(followed(1..=20, &[KIND]), 1)], NOW);
    let to_open = 1;
    let to_examine = 10 / 2;
    for step in 1..=to_open + to_examine {
        let progress = t.store.query_step(&mut query, 1, |_| unreachable!());
        assert_eq!(progress.unwrap(), Progress::More);
        assert_eq!(query.effort(), step);
    }
    let progress = t.store.query_step(&mut query, 1, |_| unreachable!());
    assert_eq!(progress.unwrap(), Progress::Done);
    assert_eq!(query.effort(), to_open + to_examine);
}

#[test]
fn 複数の_kind_と_kind_の無いフィルターでも切り替えの前後で結果が変わらない() {
    let events: Vec<Event> = (1..=120u8)
        .map(|n| {
            let kind = [1, 6, 7, 1, 8][usize::from(n % 5)];
            let author = n % 16;
            event(n, author, kind, u64::from(n / 3), &[])
        })
        .collect();
    let t = TestStore::new();
    t.write_many(&events);
    for kinds in [&[1][..], &[1, 6], &[1, 6, 7], &[]] {
        let filter = followed(1..=12, kinds);
        let sources = Query::sources_needed(std::slice::from_ref(&filter)) as u64;
        for since_at in [1, 20, 35, 39] {
            let recent = since(filter.clone(), since_at);
            effort_at(&t, &events, std::slice::from_ref(&recent), NOW);
            for most in [1, 5, 24] {
                effort_at(&t, &events, &[limit(recent.clone(), most)], NOW);
                effort_at(&t, &events, &[limit(filter.clone(), most)], NOW);
            }
        }
        let few = effort_at(&t, &events, &[limit(filter, 3)], NOW);
        assert!(few < sources, "{few} {sources}");
    }
}

#[test]
fn 切り替えの境界に同じ時刻と同じ_id_先頭のイベントがあっても重複も欠落もしない() {
    for before in 8..=14 {
        let mut events =
            timeline((0..before).map(|n| (530 - n, if n == 1 { 1 } else { STRANGER })));
        for n in 0..5u8 {
            let author = if n % 2 == 0 { n + 1 } else { STRANGER };
            let mut same_head = event(100, author, KIND, 500, &[]);
            same_head.id[12] = 9 - n;
            events.push(same_head);
            events.push(event(98 + 2 * n, author, KIND, 500, &[]));
            events[before as usize + 2 * usize::from(n) + 1].id[31] = n;
        }
        events.extend(
            timeline((1..=30).map(|n| (n, n as u8 % 16)))
                .into_iter()
                .map(|mut ev| {
                    ev.id[0] += 120;
                    ev
                }),
        );
        let ids: HashSet<Id> = events.iter().map(|ev| ev.id).collect();
        assert_eq!(ids.len(), events.len());

        let sources = 12;
        let filter = since(followed(1..=sources, &[KIND]), 1);
        let same_order = 6;
        let examined = 16.max(before as usize + 1 + same_order);
        let mut newest_first: Vec<&Event> = events.iter().collect();
        newest_first.sort_by_key(|ev| order(ev));
        let (probed, later) = newest_first.split_at(examined);
        let found = |events: &[&Event]| {
            let matching = events.iter().filter(|ev| filter.matches(**ev));
            matching.count() as u64
        };
        let to_sort = same_order as u64;
        let probing = cost_of_probing(examined as u64, found(probed)) + to_sort;
        let expected = probing + u64::from(sources) + 2 * found(later);
        assert_eq!(effort(&events, filter.clone()), expected);
        for most in 1..=16 {
            effort(&events, limit(filter.clone(), most));
        }
    }
}

#[test]
fn 期限切れと削除済みのイベントは先行走査でも切り替え後でも返さない() {
    let expires_at = NOW + 1;
    let expiration = expires_at.to_string();
    let events: Vec<Event> = (1..=60u8)
        .map(|n| {
            let tags: &[&[&str]] = if n % 4 == 0 {
                &[&["expiration", &expiration]]
            } else {
                &[]
            };
            event(n, n % 10, KIND, u64::from(n), tags)
        })
        .collect();
    let t = TestStore::new();
    t.write_many(&events);
    let deleted: Vec<Event> = events
        .iter()
        .filter(|ev| ev.pubkey[0] == 3)
        .cloned()
        .collect();
    let request = request_for(100, 3, &deleted);
    let written = t.store.write_batch([(&request, &b"{}"[..])], NOW, 1);
    assert_eq!(written.unwrap().outcomes, [Stored]);
    assert!(t.store.stats().unwrap().removing > 0);

    let mut visible = events.clone();
    visible.retain(|ev| ev.pubkey[0] != 3);
    visible.push(request);
    let filter = || followed(1..=8, &[KIND]);
    let check = |t: &TestStore| {
        for now in [NOW, expires_at] {
            for since_at in [1, 40, 55] {
                effort_at(t, &visible, &[since(filter(), since_at)], now);
            }
            for most in [1, 4, 9, 16] {
                effort_at(t, &visible, &[limit(filter(), most)], now);
            }
        }
    };
    check(&t);
    t.clean_all(NOW);
    assert_eq!(t.store.stats().unwrap().removing, 0);
    check(&t);
}

#[test]
fn 複数のフィルターでは先行フィルターが返したイベントを除く() {
    let events = timeline((1..=80).map(|n| (n / 2, n as u8 % 20)));
    let t = TestStore::new();
    t.write_many(&events);
    let finishes_by_limit = limit(followed(1..=12, &[KIND]), 4);
    let reads_all = since(followed(8..=18, &[KIND]), 36);
    let switches = since(followed(5..=14, &[]), 3);
    let without_probe = followed(1..=3, &[KIND]);
    let filters = [finishes_by_limit, reads_all, switches, without_probe];
    for first in 0..filters.len() {
        let mut filters = filters.clone();
        filters.rotate_left(first);
        effort_at(&t, &events, &filters, NOW);
        filters.reverse();
        effort_at(&t, &events, &filters, NOW);
    }
}

#[test]
fn 先行走査では一覧に無い著者のタグの照合コストを計上しない() {
    const TAGS: usize = 400;
    let mut events = timeline((1..=60).map(|n| (n, if n % 10 == 0 { 3 } else { STRANGER })));
    for ev in &mut events {
        ev.tags.push(vec!["d".into(), "x".into()]);
    }
    let light = Filter {
        tags: tag_filter(b'd', &["x"]).tags,
        ..since(followed(1..=20, &[KIND]), 41)
    };
    let probing = cost_of_probing(20, 2);
    assert_eq!(effort(&events, light.clone()), probing);

    let with_tags = |ev: &Event| with_many_tags(ev.clone(), TAGS);
    let events: Vec<Event> = events.iter().map(with_tags).collect();
    let comparisons_per_match = (TAGS as u64 + 2) / 16;
    let expected = probing + 2 * comparisons_per_match;
    assert_eq!(effort(&events, light), expected);
}

#[test]
fn ステップの間に書き込みがあっても同じイベントを_2_回返さない() {
    for budget in [1, 2, 3, 5, 9] {
        let t = TestStore::new();
        let initial = timeline((1..=60).map(|n| (n * 10, n as u8 % 16)));
        t.write_many(&initial);
        let filter = since(followed(1..=8, &[KIND]), 1);
        let mut query = Query::new(vec![filter.clone()], NOW);
        let mut got: Vec<(Reverse<u64>, Id)> = Vec::new();
        let mut added = 100u8;
        while !query.is_done() {
            let step = t.store.query_step(&mut query, budget, |rec| {
                got.push((Reverse(rec.created_at()), *rec.id()));
                ControlFlow::Continue(())
            });
            step.unwrap();
            if added < 220 {
                for created_at in [u64::from(added) * 6 - 595, 603] {
                    t.write(&event(added, added % 8 + 1, KIND, created_at, &[]));
                    added += 1;
                }
            }
        }
        assert!(got.is_sorted_by(|a, b| a < b), "順序が乱れたか重複返却した");
        for id in brute_force(&initial, &[filter], NOW) {
            assert!(got.iter().any(|(_, returned)| *returned == id));
        }
        t.verify();
    }
}

#[test]
fn 切り替えの直前に返したイベントを同じ_id_で保存し直しても_2_回返さない() {
    const EXAMINED: u64 = 16;
    let t = TestStore::new();
    for n in 1..EXAMINED as u8 {
        t.write(&event(
            n,
            STRANGER + n,
            REPLACEABLE_KIND,
            900 - u64::from(n),
            &[],
        ));
    }
    let last_probed = event(50, 1, REPLACEABLE_KIND, 800, &[]);
    let older = event(60, 2, REPLACEABLE_KIND, 700, &[]);
    t.write_many(&[last_probed.clone(), older.clone()]);

    let filter = since(followed(1..=8, &[REPLACEABLE_KIND]), 1);
    let mut query = Query::new(vec![filter], NOW);
    let mut got = Vec::new();
    let step = t.store.query_step(&mut query, usize::MAX, |rec| {
        got.push(*rec.id());
        ControlFlow::Break(())
    });
    assert_eq!(step.unwrap(), Progress::More);
    assert_eq!(got, [last_probed.id]);
    let probing = cost_of_probing(EXAMINED, 1);
    assert_eq!(query.effort(), probing);

    let newer = event(51, 1, REPLACEABLE_KIND, 850, &[]);
    assert_eq!(t.write(&newer), Replaced);
    assert_eq!(t.write(&request_for(99, 1, &[newer])), Stored);
    assert_eq!(t.write(&last_probed), Stored);
    let mut same_place = event(50, 3, REPLACEABLE_KIND, 800, &[]);
    same_place.id[8] = 0;
    assert_eq!(t.write(&same_place), Stored);

    while !query.is_done() {
        let step = t.store.query_step(&mut query, usize::MAX, |rec| {
            got.push(*rec.id());
            ControlFlow::Continue(())
        });
        step.unwrap();
    }
    assert!(
        query.effort() > probing + 8,
        "従来の方法に切り替わっていない"
    );
    assert_eq!(got, [last_probed.id, older.id]);
}
