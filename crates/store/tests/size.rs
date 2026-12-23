mod common;

use common::*;
use sabotenic_proto::{Event, KIND_VANISH};
use sabotenic_store::{StoreOptions, WriteItem, stored_bytes, writing_cost};
use sha2::{Digest, Sha256};

const EVENTS_PER_BATCH: usize = 50;

fn distinct_event(n: usize, kind: u16, tags: Vec<Vec<String>>, content_len: usize) -> Event {
    let hash = |salt: u8| -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update([salt]);
        hasher.update(n.to_be_bytes());
        hasher.finalize().into()
    };
    Event {
        id: hash(1),
        pubkey: hash(2),
        created_at: n as u64,
        kind,
        tags,
        content: "x".repeat(content_len),
        sig: [0; 64],
    }
}

fn topics(n: usize, count: usize) -> Vec<Vec<String>> {
    (0..count)
        .map(|tag| vec!["t".to_owned(), format!("{n:x}-{tag:x}")])
        .collect()
}

fn mentions(n: usize, count: usize) -> Vec<Vec<String>> {
    (0..count)
        .map(|tag| {
            let hash = Sha256::digest(format!("{n}-{tag}"));
            vec!["p".to_owned(), sabotenic_proto::hex::encode(&hash[..])]
        })
        .collect()
}

fn json_of(event: &Event) -> Vec<u8> {
    let mut json = Vec::new();
    event.write_json(&mut json);
    json
}

#[test]
fn 保存に使うバイト数の見積もりは_実際に増えるページの量に近い() {
    type Shape = (&'static str, usize, fn(usize) -> Event);
    let shapes: [Shape; 8] = [
        ("短い投稿", 4000, |n| {
            distinct_event(n, 1, mentions(n, 3), 100)
        }),
        ("ページの半分より小さい投稿", 2000, |n| {
            distinct_event(n, 1, vec![], 1_000)
        }),
        ("ページの半分を超える投稿", 2000, |n| {
            distinct_event(n, 1, vec![], 2_000)
        }),
        ("長い投稿", 200, |n| {
            distinct_event(n, 1, vec![], 120_000)
        }),
        ("短いタグの多い投稿", 100, |n| {
            distinct_event(n, 1, topics(n, 2_000), 0)
        }),
        ("大きなフォローリスト", 100, |n| {
            distinct_event(n, 3, mentions(n, 1_700), 0)
        }),
        ("対象の多い削除依頼", 100, |n| {
            let mut tags = mentions(n, 1_000);
            tags.iter_mut().for_each(|tag| "e".clone_into(&mut tag[0]));
            distinct_event(n, 5, tags, 0)
        }),
        ("消去依頼", 4000, |n| {
            let relay = ["relay", "ALL_RELAYS"].map(str::to_owned).to_vec();
            distinct_event(n, KIND_VANISH, vec![relay], 0)
        }),
    ];
    for (name, count, event) in shapes {
        let t = TestStore::with(&StoreOptions {
            map_size: 256 * 1024 * 1024,
            ..options()
        });
        let before = t.store.space().unwrap().used_bytes;
        let mut estimate = 0;
        for start in (0..count).step_by(EVENTS_PER_BATCH) {
            let events: Vec<(Event, Vec<u8>)> = (start..count.min(start + EVENTS_PER_BATCH))
                .map(event)
                .map(|event| {
                    let json = json_of(&event);
                    (event, json)
                })
                .collect();
            let items = events.iter().map(|(event, json)| match event.kind {
                KIND_VANISH => WriteItem::vanish_request(event, json),
                _ => WriteItem::event(event, json),
            });
            let written = t.store.write_batch(items, NOW, usize::MAX).unwrap();
            assert!(written.outcomes.iter().all(|outcome| outcome.is_stored()));
            assert_eq!(written.outcomes.len(), events.len());
            let sizes = events.iter().map(|(event, json)| stored_bytes(event, json));
            estimate += sizes.sum::<usize>() as u64;
        }
        let used = t.store.space().unwrap().used_bytes - before;
        let ratio = used as f64 / estimate as f64;
        assert!(
            (0.6..1.3).contains(&ratio),
            "{name}: {used} / {estimate} = {ratio:.2}"
        );
    }
}

#[test]
fn 空き容量は_統計の使用量と保存の上限に一致する() {
    let t = TestStore::new();
    for n in 0..100 {
        let event = distinct_event(n, 1, topics(n, 20), 3_000);
        write_one(&t.store, &event, &json_of(&event)).unwrap();
    }
    let (stats, space) = (t.store.stats().unwrap(), t.store.space().unwrap());
    assert_eq!(space.used_bytes, stats.used_bytes);
    assert_eq!(space.save_limit_bytes, stats.save_limit_bytes);
    assert_eq!(
        space.left_bytes(),
        stats.save_limit_bytes - stats.used_bytes
    );
    let reserved = stats.map_size - stats.save_limit_bytes;
    assert_eq!(
        space.left_for_deletion_requests_bytes(),
        space.left_bytes() + reserved / 2
    );
}

#[test]
fn 書き込みのコストは_タグと削除の対象とサイズに応じて増える() {
    let cost = |kind, tags, content_len| {
        let event = distinct_event(0, kind, tags, content_len);
        writing_cost(&event, &json_of(&event))
    };
    assert_eq!(cost(1, vec![], 0), 8);
    assert_eq!(cost(1, mentions(0, 10), 0), 18);
    assert_eq!(cost(1, vec![], 40 * 1024), 18);
    let mut targets = mentions(0, 10);
    targets
        .iter_mut()
        .for_each(|tag| "e".clone_into(&mut tag[0]));
    assert_eq!(cost(1, targets.clone(), 0), 18);
    assert_eq!(cost(5, targets, 0), 48);
}
