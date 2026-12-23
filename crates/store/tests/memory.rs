mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::hint::black_box;
use std::ops::ControlFlow;

use common::*;
use sabotenic_proto::{Event, Filter};
use sabotenic_store::{Count, Progress, Query};

const BYTES_PER_SOURCE: usize = 40;
const BYTES_PER_TAG_VALUE: usize = 16;
const BYTES_PER_QUERY: usize = 2_048;
const AUTHORS: u8 = 64;
const FIRST_KIND: u16 = 1_000;

struct Counting;

#[derive(Clone, Copy, Default)]
struct Usage {
    requested: usize,
    returned: usize,
}

thread_local! {
    static USAGE: Cell<Usage> = const { Cell::new(Usage { requested: 0, returned: 0 }) };
}

fn record(requested: usize, returned: usize) {
    let _ = USAGE.try_with(|usage| {
        let before = usage.get();
        usage.set(Usage {
            requested: before.requested + requested,
            returned: before.returned + returned,
        });
    });
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        record(layout.size(), 0);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        record(0, layout.size());
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn requested_by<T>(work: impl FnOnce() -> T) -> (T, usize) {
    let before = USAGE.get();
    let value = black_box(work());
    (value, USAGE.get().requested - before.requested)
}

fn still_held_after<T>(work: impl FnOnce() -> T) -> (T, usize) {
    let before = USAGE.get();
    let value = black_box(work());
    let after = USAGE.get();
    let requested = after.requested - before.requested;
    (value, requested - (after.returned - before.returned))
}

fn authors_and_kinds(kinds: u16) -> Filter {
    Filter {
        authors: Some((0..AUTHORS).map(|author| [author; 32]).collect()),
        kinds: Some((FIRST_KIND..FIRST_KIND + kinds).collect()),
        ..Default::default()
    }
}

fn many_tag_values() -> Filter {
    let values = (0..2_000).map(|n| format!("{n:04}").into_bytes());
    Filter {
        tags: vec![tag_condition(b't', values)],
        ..Default::default()
    }
}

fn one_event_per_source(kinds: u16) -> TestStore {
    let t = TestStore::new();
    let events: Vec<Event> = (0..kinds)
        .flat_map(|kind| (0..AUTHORS).map(move |author| (kind, author)))
        .map(|(kind, author)| {
            let mut ev = event(author, author, FIRST_KIND + kind, u64::from(kind), &[]);
            ev.id[..2].copy_from_slice(&kind.to_be_bytes());
            ev
        })
        .collect();
    t.write_many(&events);
    t
}

#[test]
fn 生成時と範囲計算時はヒープ確保を行わない() {
    let filters = vec![authors_and_kinds(64), many_tag_values(), Filter::default()];
    let (needed, requested) = requested_by(|| Query::sources_needed(&filters));
    assert_eq!((needed, requested), (4_096 + 2_000 + 1, 0));
    let (needed, requested) = requested_by(|| Count::sources_needed(&filters));
    assert_eq!((needed, requested), (4_096 + 2_000 + 1, 0));

    let for_count = filters.clone();
    let (query, requested) = requested_by(|| Query::new(filters, NOW));
    assert_eq!(requested, 0);
    assert!(!query.is_done());
    let (count, requested) = requested_by(|| Count::new(for_count, NOW));
    assert_eq!(requested, 0);
    assert!(!count.is_done());
}

#[test]
fn ステップ間で保持するメモリは処理中フィルターの範囲数で決まる() {
    for kinds in [64, 33] {
        let t = one_event_per_source(kinds);
        let filter = authors_and_kinds(kinds);
        let sources = Query::sources_needed(std::slice::from_ref(&filter));
        assert_eq!(sources, usize::from(AUTHORS) * usize::from(kinds));

        let filters = vec![filter; 3];
        let (mut query, held) = still_held_after(|| {
            let mut query = Query::new(filters, NOW);
            let progress = t.store.query_step(&mut query, sources, |_| unreachable!());
            assert_eq!(progress.unwrap(), Progress::More);
            query
        });
        let most = sources * BYTES_PER_SOURCE;
        assert!(held >= most, "{held} バイト");
        assert!(held <= most + BYTES_PER_QUERY, "{held} バイト");

        let before = USAGE.get();
        let mut found = 0;
        while !query.is_done() {
            let step = t.store.query_step(&mut query, sources, |_| {
                found += 1;
                ControlFlow::Continue(())
            });
            step.unwrap();
        }
        let after = USAGE.get();
        assert_eq!(found, sources);
        let requested = after.requested - before.requested;
        let returned = after.returned - before.returned;
        assert!(
            held + requested - returned <= BYTES_PER_QUERY,
            "処理済みフィルターの範囲が残っている"
        );
    }
}

#[test]
fn 先行走査が保持するメモリは_kind_の数で決まり切り替え後も範囲数の分を超えない() {
    const KINDS: u16 = 16;
    let t = one_event_per_source(KINDS);
    let sources = usize::from(AUTHORS) * usize::from(KINDS);
    let half_known = Filter {
        authors: Some((AUTHORS / 2..AUTHORS / 2 * 3).map(|n| [n; 32]).collect()),
        limit: Some(2 * sources as u64),
        ..authors_and_kinds(KINDS)
    };
    let held_after = |effort: usize| {
        let filters = vec![half_known.clone()];
        let (query, held) = still_held_after(|| {
            let mut query = Query::new(filters, NOW);
            let step = t
                .store
                .query_step(&mut query, effort, |_| ControlFlow::Continue(()));
            assert_eq!(step.unwrap(), Progress::More);
            query
        });
        assert_eq!(query.effort(), effort as u64);
        held
    };

    let to_open = usize::from(KINDS);
    let of_kinds = usize::from(KINDS) * BYTES_PER_SOURCE;
    let most_of_kinds = Query::most_entries_held(to_open) * BYTES_PER_SOURCE;
    let held = held_after(to_open);
    assert!(
        (of_kinds..=most_of_kinds + BYTES_PER_QUERY).contains(&held),
        "{held}"
    );

    let examined_before_known_authors = 16;
    let held = held_after(to_open + examined_before_known_authors / 2 + sources);
    let with_entries_left = sources / 2;
    assert!(held >= with_entries_left * BYTES_PER_SOURCE, "{held}");
    assert!(
        held <= sources * BYTES_PER_SOURCE + BYTES_PER_QUERY,
        "{held}"
    );
}

#[test]
fn タグ値の範囲はキー長分だけ多くメモリを持つ() {
    let t = TestStore::new();
    let filter = many_tag_values();
    let sources = Query::sources_needed(std::slice::from_ref(&filter));
    let filters = vec![filter];
    let (query, held) = still_held_after(|| {
        let mut query = Query::new(filters, NOW);
        let progress = t.store.query_step(&mut query, sources, |_| unreachable!());
        assert_eq!(progress.unwrap(), Progress::More);
        query
    });
    assert!(!query.is_done());
    let keys = sources * BYTES_PER_TAG_VALUE;
    assert!((keys..=keys + BYTES_PER_QUERY).contains(&held), "{held}");
}

fn held_after_opening(t: &TestStore, sources: usize, limit: Option<u64>) -> usize {
    let values = (0..sources).map(|n| n.to_string().into_bytes());
    let filter = Filter {
        tags: vec![tag_condition(b't', values)],
        limit,
        ..Default::default()
    };
    let filters = vec![filter];
    let (query, held) = still_held_after(|| {
        let mut query = Query::new(filters, NOW);
        let progress = t.store.query_step(&mut query, sources, |_| unreachable!());
        assert_eq!(progress.unwrap(), Progress::More);
        query
    });
    assert!(!query.is_done());
    held.checked_sub(sources * BYTES_PER_TAG_VALUE).unwrap()
}

#[test]
fn 先読みで増えるメモリは残り件数と上限で決まる() {
    const SOURCES: usize = 64;
    const EVENTS_PER_SOURCE: usize = 20;
    const MOST_READ_AHEAD: usize = 512;
    let t = TestStore::new();
    let events: Vec<Event> = (0..SOURCES * EVENTS_PER_SOURCE)
        .map(|n| {
            let tag = (n % SOURCES).to_string();
            let mut ev = event(0, 1, 1, n as u64, &[&["t", &tag]]);
            ev.id[..2].copy_from_slice(&u16::try_from(n).unwrap().to_be_bytes());
            ev
        })
        .collect();
    t.write_many(&events);

    let expected = [
        (SOURCES, None, MOST_READ_AHEAD),
        (SOURCES, Some(1_000), MOST_READ_AHEAD),
        (SOURCES, Some(100), 3 * SOURCES),
        (SOURCES, Some(16), SOURCES),
        (SOURCES, Some(15), 0),
        (8, None, 8 * 16),
        (7, None, 0),
    ];
    assert_eq!(Query::most_entries_held(SOURCES), SOURCES + MOST_READ_AHEAD);
    assert_eq!(Query::most_entries_held(8), 8 + 8 * 16);
    assert_eq!(Query::most_entries_held(7), 7);
    for (sources, limit, read_ahead) in expected {
        let held = held_after_opening(&t, sources, limit);
        let of_heads = (sources + read_ahead) * BYTES_PER_SOURCE;
        assert!(
            (of_heads..=of_heads + BYTES_PER_QUERY).contains(&held),
            "範囲 {sources} 個、limit {limit:?}：{held} バイト"
        );
        assert!(sources + read_ahead <= Query::most_entries_held(sources));
    }
}

#[test]
fn hyperloglog_のレジスタを含めても件数集計は問い合わせ_1_件分に収まる() {
    let t = TestStore::new();
    t.write_many(&[1, 2, 3].map(|n| event(n, n, 7, u64::from(n), &[&["t", "x"]])));
    let filters = vec![tag_filter(b't', &["x"])];
    let (count, held) = still_held_after(|| {
        let mut count = Count::new(filters, NOW);
        let progress = t.store.count_step(&mut count, 3);
        assert_eq!(progress.unwrap(), Progress::More);
        count
    });
    let registers = count.hll().unwrap().registers();
    assert!(registers.iter().any(|rank| *rank != 0));
    assert!(
        (registers.len()..=BYTES_PER_QUERY).contains(&held),
        "{held}"
    );
}
