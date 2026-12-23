mod common;

use std::ops::ControlFlow;
use std::thread;

use common::*;
use sabotenic_proto::{Event, EventView, Filter};
use sabotenic_store::{Count, Progress, Query, Store, WriteOutcome};

fn limit(filter: Filter, limit: u64) -> Filter {
    Filter {
        limit: Some(limit),
        ..filter
    }
}

#[test]
fn 新しい順かつ同一時刻なら_id_昇順で返す() {
    let t = TestStore::new();
    let mut same_head = event(3, 1, 1, 200, &[]);
    same_head.id[15] = 1;
    let mut same_head_later = same_head.clone();
    same_head_later.id[9] = 9;
    let events = [
        event(9, 1, 1, 100, &[]),
        same_head_later.clone(),
        event(7, 1, 1, 200, &[]),
        same_head.clone(),
        event(3, 2, 1, 200, &[]),
        event(1, 1, 1, 100, &[]),
        event(8, 1, 1, 300, &[]),
    ];
    assert_eq!(t.write_many(&events), [WriteOutcome::Stored; 7]);
    let mut expected: Vec<&Event> = events.iter().collect();
    expected.sort_by_key(|ev| (std::cmp::Reverse(ev.created_at), ev.id));
    let expected: Vec<_> = expected.iter().map(|ev| ev.id).collect();
    for budget in [1, 2, 3, 100] {
        let got = query_ids(&t.store, vec![Filter::default()], NOW, budget);
        assert_eq!(got, expected, "ステップ上限 {budget}");
        for n in 0..=expected.len() {
            let filter = limit(Filter::default(), n as u64);
            let got = query_ids(&t.store, vec![filter], NOW, budget);
            assert_eq!(got, expected[..n], "ステップ上限 {budget}、limit {n}");
        }
    }
}

#[test]
fn 期間は両端を含み時刻の境界値も扱える() {
    let t = TestStore::new();
    let times = [0, 1, 100, 101, u64::MAX - 1, u64::MAX];
    for (n, &created_at) in times.iter().enumerate() {
        t.write(&event(n as u8 + 1, 1, 1, created_at, &[]));
    }
    let query = |since, until| {
        t.query(Filter {
            since,
            until,
            ..Default::default()
        })
    };
    assert_eq!(query(None, None).len(), 6);
    assert_eq!(query(Some(0), Some(u64::MAX)).len(), 6);
    assert_eq!(query(Some(100), Some(101)), [id(4), id(3)]);
    assert_eq!(query(None, Some(0)), [id(1)]);
    assert_eq!(query(Some(u64::MAX), None), [id(6)]);
    assert!(query(Some(2), Some(1)).is_empty());
    assert!(query(Some(2), Some(99)).is_empty());
}

#[test]
fn タグ値は完全一致した場合のみ返す() {
    let t = TestStore::new();
    let long = "x".repeat(511);
    let longer = "x".repeat(512);
    let huge = "x".repeat(100_000);
    let values = ["", "a", "ab", "abc", "ab\0", &long, &longer, &huge];
    for (n, value) in values.iter().enumerate() {
        t.write(&event(n as u8 + 1, 1, 1, 100, &[&["t", value]]));
    }
    for (n, value) in values.iter().enumerate() {
        assert_eq!(
            t.query(tag_filter(b't', &[value])),
            [id(n as u8 + 1)],
            "長さ {}",
            value.len()
        );
        assert!(t.query(tag_filter(b'T', &[value])).is_empty());
    }
    assert_eq!(
        t.query(tag_filter(b't', &["a", "abc", "none", "a"])),
        [id(2), id(4)]
    );
    t.verify();
}

#[test]
fn 複数の値に一致するイベントは重複せず返す() {
    let t = TestStore::new();
    t.write(&event(
        1,
        1,
        1,
        100,
        &[&["t", "a"], &["t", "b"], &["t", "c"]],
    ));
    t.write(&event(2, 1, 1, 99, &[&["t", "b"]]));
    let filter = tag_filter(b't', &["a", "b", "c"]);
    for budget in [1, 2, 3, 100] {
        let got = query_ids(&t.store, vec![filter.clone()], NOW, budget);
        assert_eq!(got, [id(1), id(2)]);
    }
    assert_eq!(t.store.count_all(vec![filter], NOW).unwrap(), 2);
}

#[test]
fn 複数のフィルターに一致するイベントは重複せず返す() {
    let t = TestStore::new();
    for n in 1..=6u8 {
        t.write(&event(n, n % 2, 1, u64::from(n), &[]));
    }
    let author = |author: u8| Filter {
        authors: Some(vec![[author; 32]]),
        ..Default::default()
    };
    let filters = vec![
        limit(author(1), 2),
        limit(Filter::default(), 5),
        limit(author(0), 0),
        author(0),
    ];
    for budget in [1, 2, 3, 100] {
        let got = query_ids(&t.store, filters.clone(), NOW, budget);
        assert_eq!(got, [id(5), id(3), id(6), id(4), id(2)]);
    }
    assert_eq!(t.store.count_all(filters, NOW).unwrap(), 6);
    assert!(query_ids(&t.store, vec![], NOW, 1).is_empty());
}

#[test]
fn 後続フィルターが空でも先行フィルターを最後まで走査する() {
    let t = TestStore::new();
    t.write_many(&[event(1, 1, 1, 1, &[]), event(2, 1, 1, 2, &[])]);
    let empty = Filter {
        ids: Some(vec![]),
        ..Default::default()
    };
    let filters = vec![empty.clone(), Filter::default(), empty];
    assert_eq!(query_ids(&t.store, filters, NOW, 1), [id(2), id(1)]);
}

#[test]
fn 結果が空と確定するクエリは生成時点で完了している() {
    let nothing = [
        limit(Filter::default(), 0),
        Filter {
            authors: Some(vec![]),
            kinds: Some(vec![1]),
            ..Default::default()
        },
        tag_filter(b't', &[]),
        Filter {
            since: Some(2),
            until: Some(1),
            ..Default::default()
        },
    ];
    for filter in &nothing {
        assert!(Query::new(vec![filter.clone()], NOW).is_done());
        assert_eq!(Query::sources_needed(std::slice::from_ref(filter)), 0);
    }
    assert!(Query::new(nothing.to_vec(), NOW).is_done());
    assert!(Query::new(vec![], NOW).is_done());
    assert!(Count::new(nothing[1..].to_vec(), NOW).is_done());
    assert_eq!(Count::sources_needed(&nothing[1..]), 0);

    assert!(!Count::new(nothing.to_vec(), NOW).is_done());
    assert_eq!(
        Count::sources_needed(&nothing),
        1,
        "件数カウントでは limit を無視する"
    );
    let with_result = [&nothing[..], &[Filter::default()]].concat();
    assert!(!Query::new(with_result, NOW).is_done());
}

#[test]
fn 途中で中断しても続きから再開できる() {
    let t = TestStore::new();
    for n in 1..=5u8 {
        t.write(&event(n, 1, 1, 100, &[]));
    }
    let mut query = Query::new(vec![Filter::default()], NOW);
    let mut got = Vec::new();
    while !query.is_done() {
        t.store
            .query_step(&mut query, usize::MAX, |rec| {
                got.push(*rec.id());
                ControlFlow::Break(())
            })
            .unwrap();
    }
    assert_eq!(got, [id(1), id(2), id(3), id(4), id(5)]);
}

#[test]
fn 入力した_json_がそのまま返る() {
    let t = TestStore::new();
    let ev = event(1, 1, 1, 100, &[&["t", "x"]]);
    for (n, len) in [(1u8, 0usize), (2, 10), (3, 5_000), (4, 300_000)] {
        let ev = Event {
            id: id(n),
            ..ev.clone()
        };
        let json = vec![n; len];
        write_one(&t.store, &ev, &json).unwrap();
        let filter = Filter {
            ids: Some(vec![ev.id]),
            ..Default::default()
        };
        let mut seen = 0;
        t.store
            .query_all(vec![filter], NOW, |rec| {
                assert_eq!(rec.json(), json);
                assert_eq!(rec.created_at(), 100);
                seen += 1;
                ControlFlow::Continue(())
            })
            .unwrap();
        assert_eq!(seen, 1);
    }
}

#[test]
fn ステップ間で更新されても整合性が保たれる() {
    let t = TestStore::new();
    for n in 1..=20u8 {
        t.write(&event(n, 1, 1, u64::from(n) * 10, &[&["t", "x"]]));
    }
    let mut query = Query::new(vec![tag_filter(b't', &["x"])], NOW);
    let mut got = Vec::new();
    let mut step = 0u8;
    loop {
        let progress = t
            .store
            .query_step(&mut query, 2, |rec| {
                got.push(rec.id()[0]);
                ControlFlow::Continue(())
            })
            .unwrap();
        if progress == Progress::Done {
            break;
        }
        step += 1;
        if let Some(target) = 18u8.checked_sub(step).filter(|n| *n > 0 && n % 3 == 0) {
            let request = event(100 + step, 1, 5, 1, &[&["e", &hex(&id(target))]]);
            t.write(&request);
        }
        t.write(&event(150 + step, 1, 1, 500, &[&["t", "x"]]));
    }
    let mut sorted = got.clone();
    sorted.sort_unstable_by(|a, b| b.cmp(a));
    sorted.dedup();
    assert_eq!(got, sorted, "順序が乱れたか重複返却した");
    for n in (1..=20).filter(|n| n % 3 != 0 || *n > 17) {
        assert!(got.contains(&n), "{n} が無い");
    }
    t.verify();
}

#[test]
fn 件数カウントは_limit_を無視しステップ分割しても変わらない() {
    let t = TestStore::new();
    for n in 1..=10u8 {
        let expiration = if n <= 3 { "1001" } else { "9999" };
        t.write(&event(
            n,
            1,
            u16::from(n % 2) + 1,
            100,
            &[&["t", "x"], &["expiration", expiration]],
        ));
        t.write(&event(n + 100, 2, 1, 100, &[&["t", "x"]]));
    }
    let cases = [
        (limit(Filter::default(), 1), 20, 17),
        (tag_filter(b't', &["x"]), 20, 17),
        (
            Filter {
                kinds: Some(vec![1]),
                ..tag_filter(b't', &["x"])
            },
            15,
            14,
        ),
        (
            Filter {
                authors: Some(vec![[2; 32]]),
                kinds: Some(vec![1]),
                ..Default::default()
            },
            10,
            10,
        ),
    ];
    for (filter, at_1000, at_1001) in cases {
        for (now, expected) in [(1000, at_1000), (1001, at_1001)] {
            for budget in [1, 7, usize::MAX] {
                let mut count = Count::new(vec![filter.clone()], now);
                while t.store.count_step(&mut count, budget).unwrap() == Progress::More {}
                assert!(count.is_done());
                assert_eq!(count.total(), expected, "{filter:?}");
            }
        }
    }
}

#[test]
fn 再オープンしてもデータが保持される() {
    let dir = temp_dir();
    let events = [
        event(1, 1, 1, 100, &[&["t", "x"]]),
        event(2, 1, 10002, 101, &[]),
        event(3, 1, 5, 102, &[&["e", &hex(&id(4))]]),
    ];
    {
        let store = open(dir.path());
        write_all(&store, &events, NOW);
        store.sync().unwrap();
        assert!(Store::open(dir.path(), &options()).is_err());
    }
    let store = open(dir.path());
    store.verify().unwrap();
    let got = query_ids(&store, vec![Filter::default()], NOW, usize::MAX);
    assert_eq!(got, [id(3), id(2), id(1)]);
    let outcomes = write_all(
        &store,
        &[
            event(1, 1, 1, 100, &[]),
            event(4, 1, 1, 100, &[]),
            event(5, 1, 10002, 100, &[]),
            event(6, 1, 1, 100, &[]),
        ],
        NOW,
    );
    use WriteOutcome::*;
    assert_eq!(outcomes, [Duplicate, Deleted, Superseded, Stored]);
    store.verify().unwrap();
}

#[test]
fn 統計() {
    let t = TestStore::new();
    let empty = t.store.stats().unwrap();
    assert_eq!(empty.events, 0);
    for n in 1..=50u8 {
        t.write(&event(n, 1, 1, 100, &[&["t", "x"], &["p", "y"]]));
    }
    let stats = t.store.stats().unwrap();
    assert_eq!(stats.events, 50);
    assert_eq!(stats.map_size, MAP_SIZE as u64);
    assert_eq!(stats.save_limit_bytes, MAP_SIZE as u64 / 8 * 7);
    assert_eq!((stats.removing, stats.deletion_marks), (0, 0));
    assert!(stats.used_bytes > empty.used_bytes);
    assert!(stats.used_bytes <= stats.file_bytes && stats.file_bytes <= stats.map_size);
    assert_eq!(stats.max_readers, 126);
    let by_tag = stats.databases.iter().find(|db| db.name == "by_tag");
    assert_eq!(by_tag.unwrap().entries, 100);
}

#[test]
fn 複数スレッドから同時に利用できる() {
    fn assert_shared<T: Clone + Send + Sync + 'static>(_: &T) {}
    fn assert_send<T: Send + 'static>(_: &T) {}
    let t = TestStore::new();
    assert_shared(&t.store);
    assert_send(&Query::new(vec![], 0));

    let readers: Vec<_> = (0..4)
        .map(|_| {
            let store = t.store.clone();
            thread::spawn(move || {
                let mut last = 0;
                while last < 200 {
                    let got = query_ids(&store, vec![Filter::default()], NOW, 16).len();
                    assert!(got >= last, "可視だったイベントが減少した");
                    last = got;
                }
            })
        })
        .collect();
    for n in 0..200u8 {
        t.write(&event(n, 1, 1, u64::from(n), &[&["t", "x"]]));
    }
    for reader in readers {
        reader.join().unwrap();
    }
    t.verify();
}

#[test]
fn id_の先頭_16_バイトが同じなら重複とみなす() {
    let t = TestStore::new();
    let ev = event(1, 1, 1, 100, &[]);
    let mut other = ev.clone();
    other.id[16] = 9;
    assert_eq!(t.write(&ev), WriteOutcome::Stored);
    assert_eq!(t.write(&other), WriteOutcome::Duplicate);
    let by_id = |id| Filter {
        ids: Some(vec![id]),
        ..Default::default()
    };
    assert_eq!(t.query(by_id(ev.id)), [ev.id]);
    assert!(t.query(by_id(other.id)).is_empty());
}

#[test]
fn 公開鍵の先頭_16_バイトが同じでも別の著者として扱う() {
    let t = TestStore::new();
    let mut twin = event(2, 1, 1, 101, &[]);
    twin.pubkey[16] = 9;
    let events = [event(1, 1, 1, 100, &[]), twin.clone()];
    t.write_many(&events);
    let author = |pubkey, kinds| Filter {
        authors: Some(vec![pubkey]),
        kinds,
        ..Default::default()
    };
    for kinds in [None, Some(vec![1])] {
        assert_eq!(t.query(author([1; 32], kinds.clone())), [id(1)]);
        assert_eq!(t.query(author(twin.pubkey, kinds.clone())), [id(2)]);
        let both = vec![author([1; 32], kinds.clone()), author(twin.pubkey, kinds)];
        assert_eq!(query_ids(&t.store, both, NOW, 1), [id(1), id(2)]);
    }
    let both = Filter {
        authors: Some(vec![[1; 32], twin.pubkey]),
        ..Default::default()
    };
    assert_eq!(t.query(both.clone()), [id(2), id(1)]);
    assert_eq!(t.store.count_all(vec![both], NOW).unwrap(), 2);

    let mut unknown = [1; 32];
    unknown[31] = 7;
    assert!(t.query(author(unknown, None)).is_empty());
    let counted = t.store.count_all(vec![author(unknown, None)], NOW);
    assert_eq!(
        counted.unwrap(),
        2,
        "索引のみで数える件数は公開鍵の先頭 16 バイトで判定する"
    );
}
