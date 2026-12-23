mod common;

use std::ops::ControlFlow;

use common::*;
use sabotenic_proto::{Event, Filter, TagFilter};
use sabotenic_store::WriteOutcome::*;
use sabotenic_store::{Cleaned, Count, Progress, Query, StoreOptions};

const MANY_TAGS: usize = 2_000;

fn heavy_events(count: u8, tags: &[&[&str]]) -> Vec<Event> {
    (1..=count)
        .map(|n| with_many_tags(event(n, 1, 1, u64::from(n), tags), MANY_TAGS))
        .collect()
}

fn index_entries(t: &TestStore) -> u64 {
    let stats = t.store.stats().unwrap();
    let indexes = stats
        .databases
        .iter()
        .filter(|db| db.name.starts_with("by_"));
    indexes.map(|db| db.entries).sum()
}

#[test]
fn 書き込みは索引項目数でステップ分割し残りは次回呼び出しで書く() {
    let t = TestStore::new();
    let events = heavy_events(5, &[]);
    let json = b"{}".as_slice();
    let items = events.iter().map(|ev| (ev, json));
    let written = t.store.write_batch(items.clone(), NOW, BUDGET).unwrap();
    assert_eq!(written.outcomes, [Stored, Stored]);
    let written = t.store.write_batch(items.skip(2), NOW, 1).unwrap();
    assert_eq!(written.outcomes, [Stored], "1 件は必ず進む");
    assert_eq!(
        t.write_many(&events),
        [Duplicate, Duplicate, Duplicate, Stored, Stored]
    );
    assert_eq!(t.all().len(), 5);
    t.verify();
}

#[test]
fn 多数イベント対象の削除依頼は即時反映され段階的にクリーンアップされる() {
    let t = TestStore::new();
    let mut events = heavy_events(12, &[&["d", "x"]]);
    assert_eq!(t.write_many(&events), [Stored; 12]);
    let kept = with_many_tags(event(50, 2, 1, 1, &[&["d", "x"]]), 3);
    t.write(&kept);

    let request = request_for(100, 1, &events);
    let written = t
        .store
        .write_batch([(&request, &b"{}"[..])], NOW, 100)
        .unwrap();
    assert_eq!(written.outcomes, [Stored]);
    assert!(written.cleaned.has_backlog);

    let mut steps = 0;
    loop {
        assert_eq!(t.all(), [request.id, kept.id]);
        assert_eq!(t.query(tag_filter(b'd', &["x"])), [kept.id]);
        let count = |filter| t.store.count_all(vec![filter], NOW).unwrap();
        assert_eq!(count(Filter::default()), 2);
        assert_eq!(count(tag_filter(b'd', &["x"])), 1);
        let by_ids = Filter {
            ids: Some(events.iter().map(|ev| ev.id).collect()),
            ..Default::default()
        };
        assert!(t.query(by_ids).is_empty());
        assert!(events.iter().all(|ev| !t.store.contains(&ev.id).unwrap()));
        assert_eq!(
            t.entries("by_id"),
            2,
            "クリーンアップ完了前に ID では引けなくなる"
        );
        assert_eq!(t.store.stats().unwrap().events, 2);
        t.verify();

        let before = index_entries(&t);
        let cleaned = t.store.clean_up(NOW, 1_500).unwrap();
        assert!(before - index_entries(&t) <= 1_500);
        steps += 1;
        if !cleaned.has_backlog {
            break;
        }
    }
    assert!(steps >= 12 * MANY_TAGS / 1_500, "{steps} 回");
    assert_eq!(t.entries("removing"), 0);
    assert_eq!(t.entries("events"), 2);
    assert_eq!(t.write_many(&events), [Deleted; 12]);
    events.clear();
    t.verify();
}

#[test]
fn 置き換えを上限まで書き込み続けても_書いた分と同じコストのクリーンアップで残りが無くなる() {
    const ADDRESSES: u32 = 200;
    const ROUNDS: u32 = 5;
    const BUDGET: usize = 400;
    for tags in [0, 3] {
        let t = TestStore::new();
        let events: Vec<Event> = (0..ADDRESSES * ROUNDS)
            .map(|n| {
                let kind = 10_000 + (n % ADDRESSES) as u16;
                numbered(n, kind, tags)
            })
            .collect();
        let jsons: Vec<Vec<u8>> = events.iter().map(json).collect();
        let mut done = 0;
        while done < events.len() {
            let items = events.iter().zip(jsons.iter().map(Vec::as_slice));
            let written = t.store.write_batch(items.skip(done), NOW, BUDGET);
            let written = written.unwrap();
            assert!((1..=BUDGET).contains(&written.spent), "{}", written.spent);
            done += written.outcomes.len();
            let cleaned = t.store.clean_up(NOW, written.spent).unwrap();
            assert!(!cleaned.has_backlog, "{done} 件目");
            assert_eq!(t.entries("removing"), 0, "{done} 件目");
        }
        assert_eq!(t.entries("events"), u64::from(ADDRESSES));
        t.verify();
    }
}

#[test]
fn クリーンアップ途中で閉じても再オープンして続きから進める() {
    let mut t = TestStore::new();
    let events = heavy_events(2, &[]);
    t.write_many(&events);
    let request = request_for(100, 1, &events);
    let written = t.store.write_batch([(&request, &b"{}"[..])], NOW, 1);
    assert!(written.unwrap().cleaned.has_backlog);

    let mut steps = 0;
    while t.store.clean_up(NOW, 700).unwrap().has_backlog {
        steps += 1;
        let left = index_entries(&t);
        t = t.reopen();
        assert_eq!(index_entries(&t), left);
        assert_eq!(t.all(), [request.id]);
        t.verify();
    }
    assert!(steps >= 5, "{steps} 回");
    assert_eq!(t.entries("events"), 1);
    t.verify();
}

#[test]
fn クリーンアップ待ちのイベントと同一のものを再保存できる() {
    let t = TestStore::new();
    let first = with_many_tags(event(1, 1, 10002, 100, &[&["d", "x"]]), MANY_TAGS);
    let second = event(2, 1, 10002, 200, &[]);
    let write = |ev: &Event| {
        let written = t.store.write_batch([(ev, &b"{}"[..])], NOW, 1).unwrap();
        written.outcomes[0]
    };
    assert_eq!(write(&first), Stored);
    assert_eq!(write(&second), Replaced);
    assert_eq!(write(&first), Superseded);
    assert_eq!(write(&request_for(9, 1, &[second])), Stored);
    assert_eq!(write(&first), Stored);
    assert_eq!(write(&first), Duplicate);
    assert_eq!(t.store.stats().unwrap().removing, 2);
    t.verify();

    let visible = |t: &TestStore| {
        assert!(t.store.contains(&first.id).unwrap());
        assert_eq!(t.query(tag_filter(b'd', &["x"])), [first.id]);
        t.verify();
    };
    visible(&t);
    assert_eq!(t.clean_all(NOW).removed, 2);
    visible(&t);
    assert_eq!(write(&event(3, 1, 10002, 150, &[])), Replaced);
    t.clean_all(NOW);
    assert_eq!(t.all(), [id(9), id(3)]);
    t.verify();
}

#[test]
fn 期限切れ削除も索引項目数でステップ分割する() {
    let t = TestStore::new();
    let events = heavy_events(8, &[&["expiration", "1001"]]);
    t.write_many(&events);
    assert_eq!(t.store.clean_up(NOW, 100).unwrap(), Cleaned::default());

    let now = 1_001;
    let (mut steps, mut removed) = (0, 0);
    loop {
        assert_eq!(
            t.store.count_all(vec![Filter::default()], now).unwrap(),
            0,
            "期限切れ削除の途中でも参照されない"
        );
        let before = index_entries(&t);
        let cleaned = t.store.clean_up(now, 1_000).unwrap();
        assert!(before - index_entries(&t) <= 1_000);
        let findable = events.iter().filter(|ev| t.store.contains(&ev.id).unwrap());
        assert_eq!(findable.count() as u64, t.store.stats().unwrap().events);
        (steps, removed) = (steps + 1, removed + cleaned.removed);
        t.verify();
        if !cleaned.has_backlog {
            break;
        }
    }
    assert!(steps >= 16, "{steps} 回");
    assert_eq!(removed, 8);
    assert_eq!(index_entries(&t), 0);
}

#[test]
fn 書き込み処理の余剰コストをクリーンアップに充てる() {
    let t = TestStore::new();
    let json = b"{}".as_slice();
    let old = event(1, 1, 10002, 100, &[&["t", "x"]]);
    let new = event(2, 1, 10002, 101, &[]);
    let written = t
        .store
        .write_batch([(&old, json), (&new, json)], NOW, BUDGET)
        .unwrap();
    assert_eq!(written.outcomes, [Stored, Replaced]);
    let expected = Cleaned {
        removed: 1,
        ..Cleaned::default()
    };
    assert_eq!(written.cleaned, expected);
    assert_eq!(t.entries("events"), 1);
    t.verify();
}

#[test]
fn 書き込みが無い呼び出しでもクリーンアップ残有無を報告する() {
    let t = TestStore::new();
    let nothing: [(&Event, &[u8]); 0] = [];
    let written = t.store.write_batch(nothing, NOW, BUDGET).unwrap();
    assert!(written.outcomes.is_empty());
    assert_eq!(written.cleaned, Cleaned::default());
    t.write(&event(1, 1, 1, 1, &[&["expiration", "1001"]]));
    assert!(
        !t.store
            .write_batch(nothing, NOW, 0)
            .unwrap()
            .cleaned
            .has_backlog
    );
    let late = t.store.write_batch(nothing, 1_001, 0).unwrap();
    assert!(late.cleaned.has_backlog);
}

fn steps(t: &TestStore, filters: Vec<Filter>, budget: usize) -> (usize, usize) {
    let mut query = Query::new(filters, NOW);
    let (mut steps, mut found) = (0, 0);
    loop {
        let progress = t.store.query_step(&mut query, budget, |_| {
            found += 1;
            ControlFlow::Continue(())
        });
        steps += 1;
        if progress.unwrap() == Progress::Done {
            return (steps, found);
        }
    }
}

fn unmatched_values(salt: u8) -> TagFilter {
    let values = (0..500).map(|n| format!("none-{salt}-{n}").into_bytes());
    tag_condition(b't', values)
}

#[test]
fn 照合の処理コストが大きいクエリはレコード数より細かくステップ分割する() {
    const RECORDS: usize = 20;
    const TAGS: usize = 500;
    let t = TestStore::new();
    let events: Vec<Event> = (1..=RECORDS as u8)
        .map(|n| with_many_tags(event(n, 1, 1, u64::from(n), &[&["d", "x"]]), TAGS))
        .collect();
    t.write_many(&events);

    let light = tag_filter(b'd', &["x"]);
    let (light_steps, found) = steps(&t, vec![light.clone()], 300);
    assert_eq!(found, RECORDS);
    assert!(light_steps <= 5, "{light_steps} 回");

    let mut heavy = light.clone();
    heavy.tags.push(unmatched_values(0));
    let (heavy_steps, found) = steps(&t, vec![heavy.clone()], 300);
    assert_eq!(found, 0);
    assert!(heavy_steps >= RECORDS, "{heavy_steps} 回");

    let mut count = Count::new(vec![heavy], NOW);
    let mut count_steps = 1;
    while t.store.count_step(&mut count, 300).unwrap() == Progress::More {
        count_steps += 1;
    }
    assert_eq!(count.total(), 0);
    assert!(count_steps >= RECORDS, "{count_steps} 回");

    let mut filters: Vec<Filter> = (0..9)
        .map(|salt| Filter {
            tags: vec![unmatched_values(salt)],
            ..Default::default()
        })
        .collect();
    filters.push(light);
    let (steps_before_last, _) = steps(&t, filters[..9].to_vec(), 300);
    let (all_steps, found) = steps(&t, filters, 300);
    assert_eq!(found, RECORDS);
    assert!(
        all_steps - steps_before_last >= RECORDS - 1,
        "{steps_before_last} 回から {all_steps} 回"
    );
}

#[test]
fn 読み出しバイト数が大きいクエリは細かくステップ分割する() {
    const JSON_LEN: usize = 100_000;
    let t = TestStore::new();
    let json = vec![b'x'; JSON_LEN];
    for n in 1..=30u8 {
        let ev = event(n, 1, 1, u64::from(n), &[]);
        assert_eq!(write_one(&t.store, &ev, &json).unwrap(), Stored);
    }
    let budget = 100;
    let mut query = Query::new(vec![Filter::default()], NOW);
    let mut total = 0;
    while !query.is_done() {
        let mut bytes = 0;
        t.store
            .query_step(&mut query, budget, |rec| {
                bytes += rec.json().len();
                ControlFlow::Continue(())
            })
            .unwrap();
        assert!(bytes <= budget * 4_096 + JSON_LEN, "{bytes} バイト");
        total += bytes;
    }
    assert_eq!(total, 30 * JSON_LEN);
}

fn small_store(reserved_size: usize) -> TestStore {
    TestStore::with(&StoreOptions {
        reserved_size,
        ..StoreOptions {
            map_size: 4 * 1024 * 1024,
            ..options()
        }
    })
}

fn numbered(n: u32, kind: u16, tags: usize) -> Event {
    let mut ev = with_many_tags(event(0, 1, kind, u64::from(n), &[]), tags);
    ev.id = [0x11; 32];
    ev.id[..4].copy_from_slice(&n.wrapping_mul(0x9e37_79b1).to_be_bytes());
    for (at, tag) in ev.tags.iter_mut().enumerate() {
        tag[1] = format!("{n}-{at}");
    }
    ev
}

fn fill(t: &TestStore, tags: usize, json_len: usize) -> Vec<Event> {
    let json = vec![b'x'; json_len];
    let mut stored = Vec::new();
    let mut refused_in_a_row = 0;
    for n in 0.. {
        let ev = numbered(n, 1, tags);
        match write_one(&t.store, &ev, &json).unwrap() {
            Stored => {
                stored.push(ev);
                refused_in_a_row = 0;
            }
            Full => refused_in_a_row += 1,
            other => panic!("{other:?}"),
        }
        if refused_in_a_row == 5 {
            break;
        }
    }
    stored
}

#[test]
fn 空き容量が少なくなると新規保存を拒否し削除とクリーンアップを継続する() {
    for (tags, json_len) in [(0, 100), (0, 50_000), (30, 500), (400, 10)] {
        let t = small_store(1024 * 1024);
        let stored = fill(&t, tags, json_len);
        assert!(stored.len() > 5, "{} 件", stored.len());
        let stats = t.store.stats().unwrap();
        assert!(stats.used_bytes <= stats.save_limit_bytes);
        let next = (10 + tags + json_len / 4_096) as u64 * 4_096;
        assert!(stats.used_bytes + next >= stats.save_limit_bytes);
        assert!(!Full.is_stored() && !Full.should_broadcast());
        t.verify();

        let half = stored.len() / 2;
        for (n, targets) in stored[..half].chunks(20).enumerate() {
            let mut request = request_for(0, 1, targets);
            request.id = [0xee; 32];
            request.id[..8].copy_from_slice(&(n as u64).to_be_bytes());
            assert_eq!(t.write(&request), Stored, "タグ {tags} 個、{n} 件目の依頼");
        }
        t.clean_all(NOW);
        t.verify();
        let after = t.store.stats().unwrap();
        assert!(after.used_bytes < stats.used_bytes);
        assert_eq!(after.deletion_marks, half as u64);
        let json = vec![b'x'; json_len];
        let again = numbered(1_000_000, 1, tags);
        assert_eq!(write_one(&t.store, &again, &json).unwrap(), Stored);
    }
}

#[test]
fn 削除依頼の適用を無効にすれば_依頼も他のイベントと同じ容量の上限に従う() {
    let outcome_when_full = |apply_deletion_requests| {
        let t = TestStore::with(&StoreOptions {
            map_size: 4 * 1024 * 1024,
            reserved_size: 1024 * 1024,
            apply_deletion_requests,
            ..options()
        });
        let stored = fill(&t, 0, 100);
        let mut request = request_for(0, 1, &stored[..20]);
        request.id = [0xee; 32];
        t.write(&request)
    };
    assert_eq!(outcome_when_full(true), Stored);
    assert_eq!(outcome_when_full(false), Full);
}

#[test]
fn 予約領域を_0_に設定しても満杯後にクリーンアップが進む() {
    for (tags, json_len) in [(0, 100), (0, 50_000), (30, 500), (400, 10)] {
        let t = small_store(0);
        let json = vec![b'x'; json_len];
        let mut stored = 0u32;
        let mut refused = 0;
        for n in 0.. {
            let mut ev = numbered(n, 1, tags);
            ev.tags.push(vec!["expiration".into(), "1001".into()]);
            match write_one(&t.store, &ev, &json).unwrap() {
                Stored => stored += 1,
                Full => refused += 1,
                other => panic!("{other:?}"),
            }
            if refused == 20 {
                break;
            }
        }
        t.verify();
        let mut removed = 0;
        for _ in 0..100_000 {
            let cleaned = t.store.clean_up(1_001, BUDGET).unwrap();
            removed += cleaned.removed;
            if !cleaned.has_backlog {
                break;
            }
        }
        assert_eq!(
            removed,
            u64::from(stored),
            "タグ {tags} 個、本文 {json_len}"
        );
        assert_eq!(index_entries(&t), 0);
        t.verify();
    }
}

#[test]
fn 大きなバッチが満杯に達しても保存可能な分は書き込む() {
    let events: Vec<Event> = (0..1_500).map(|n| numbered(n, 1, 30)).collect();
    let stored = |budget| {
        let t = small_store(0);
        let outcomes = write_in_steps(&t.store, &events, NOW, budget);
        assert!(outcomes.iter().all(|o| matches!(o, Stored | Full)));
        t.verify();
        let stored = outcomes.iter().filter(|o| **o == Stored).count();
        assert_eq!(t.all().len(), stored);
        stored
    };
    let (one_by_one, at_once) = (stored(1), stored(usize::MAX));
    assert!((100..1_500).contains(&one_by_one), "{one_by_one} 件");
    assert!(
        at_once >= one_by_one / 2,
        "{one_by_one} 件に対して {at_once} 件"
    );
}

#[test]
fn 容量超過の_1_件は他のイベントの保存を妨げない() {
    for reserved_size in [0, 1024 * 1024] {
        let t = small_store(reserved_size);
        let huge = vec![b'x'; 8 * 1024 * 1024];
        let small = b"{}".as_slice();
        let events: Vec<Event> = (1..=5).map(|n| event(n, 1, 1, 1, &[])).collect();
        let items = events.iter().enumerate().map(|(n, ev)| {
            let json = if n == 2 { huge.as_slice() } else { small };
            (ev, json)
        });
        let mut outcomes = Vec::new();
        while outcomes.len() < events.len() {
            let rest = items.clone().skip(outcomes.len());
            outcomes.extend(t.store.write_batch(rest, NOW, BUDGET).unwrap().outcomes);
        }
        assert_eq!(outcomes, [Stored, Stored, Full, Stored, Stored]);
        t.verify();
    }
}

#[test]
fn 未到着イベント向けの削除マーカーは上限数に制限する() {
    const LIMIT: u64 = 50;
    let t = TestStore::with(&StoreOptions {
        max_deletion_marks: LIMIT,
        ..options()
    });
    let unseen: Vec<Event> = (0..250).map(|n| event(n, 1, 1, 100, &[])).collect();
    for (n, targets) in unseen.chunks(50).enumerate() {
        t.write(&Event {
            id: [251 + n as u8; 32],
            ..request_for(0, 1, targets)
        });
        assert_eq!(t.store.stats().unwrap().deletion_marks, LIMIT);
    }
    let outcomes = t.write_many(&unseen);
    let deleted = |range: std::ops::Range<usize>| {
        let hits = outcomes[range].iter().filter(|o| **o == Deleted).count();
        hits as u64
    };
    assert_eq!(deleted(0..250), LIMIT);
    assert!(deleted(0..50) < LIMIT, "古い削除マーカーが追い出される");
    assert!(deleted(200..250) > 0, "新しい削除マーカーが記録される");
    t.verify();
}

#[test]
fn 実削除済みイベントの削除マーカーは上限を超えても保持される() {
    let t = TestStore::with(&StoreOptions {
        max_deletion_marks: 5,
        ..options()
    });
    let events: Vec<Event> = (1..=40).map(|n| event(n, 1, 1, 100, &[])).collect();
    t.write_many(&events);
    t.write(&request_for(100, 1, &events));
    let unseen: Vec<Event> = (101..=200).map(|n| event(n, 1, 1, 100, &[])).collect();
    t.write(&request_for(201, 1, &unseen));
    assert_eq!(t.store.stats().unwrap().deletion_marks, 40);
    assert_eq!(t.write_many(&events), [Deleted; 40]);
    t.verify();
}
