use sabotenic_search::{Limits, Search, Segment, Source};
use sabotenic_store::WriteItem;

use super::*;
use crate::search::inspection::INSPECT_AFTER_SECS;

const HOUR: u64 = 60 * 60;
const HOURS_PROMISED: u64 = 24;
const AUTHOR: u64 = 1;
const LEAVING: u64 = 2;
const SECRET: &str = "あいことば";
const SMALLEST_GRAM_OF_SECRET: u64 = ('あ' as u64) << 42;

fn one_segment() -> IndexerOptions {
    IndexerOptions {
        memory_bytes: 16 * 1024 * 1024,
        serials_per_segment: 100_000,
        sync_store_first: false,
    }
}

fn signed(author: u64, created_at: u64, kind: u16, tags: &[[&str; 2]], content: &str) -> Event {
    let tags = tags.iter().map(|tag| tag.map(str::to_owned).to_vec());
    SigningKey::from_seed(author).sign_event(created_at, kind, tags.collect(), content)
}

fn store_all(stage: &Stage, events: &[Event]) {
    let jsons: Vec<Vec<u8>> = (events.iter())
        .map(|event| {
            let mut json = Vec::new();
            event.write_json(&mut json);
            json
        })
        .collect();
    let items = events.iter().zip(jsons.iter().map(Vec::as_slice));
    let written = stage.store().write_batch(items, NOW, usize::MAX).unwrap();
    assert_eq!(written.outcomes, vec![WriteOutcome::Stored; events.len()]);
}

fn store_mixed(stage: &Stage, pairs: u64) {
    let events: Vec<Event> = (0..pairs)
        .flat_map(|n| {
            [
                signed(AUTHOR, n, 1, &[], "サボテン"),
                signed(LEAVING, n, 1, &[], SECRET),
            ]
        })
        .collect();
    store_all(stage, &events);
}

fn vanish(stage: &Stage, author: u64) {
    let event = signed(author, NOW, 62, &[["relay", "ALL_RELAYS"]], "");
    let mut json = Vec::new();
    event.write_json(&mut json);
    let request = WriteItem::vanish_request(&event, &json);
    let written = stage.store().write_batch([request], NOW, usize::MAX);
    assert_eq!(written.unwrap().outcomes, [WriteOutcome::Stored]);
    clean_all(stage, NOW);
}

fn clean_all(stage: &Stage, now: u64) {
    while stage.store().clean_up(now, usize::MAX).unwrap().has_backlog {}
}

fn contents(paths: &[PathBuf]) -> Vec<Vec<u8>> {
    (paths.iter())
        .map(|path| std::fs::read(path).unwrap())
        .collect()
}

fn files_mention(stage: &Stage, word: &str) -> bool {
    contents(&stage.segment_paths()).iter().any(|bytes| {
        let segment = Source::Segment(Segment::open(bytes).unwrap());
        let limits = Limits {
            steps: usize::MAX,
            candidates: 1,
        };
        let mut found = Vec::new();
        let mut search = Search::new(&Terms::parse(word));
        search.advance(&[segment], limits, &mut found).unwrap();
        !found.is_empty()
    })
}

fn files_contain(stage: &Stage, wanted: &[u8]) -> bool {
    let files = contents(&stage.segment_paths());
    (files.iter()).any(|bytes| bytes.windows(wanted.len()).any(|part| part == wanted))
}

fn built_from_scratch(stage: &Stage) -> Vec<Vec<u8>> {
    let dir = temporary_dir();
    let index = Arc::new(SearchIndex::new(KINDS.to_vec(), 1_000));
    let folder = Folder::open(dir.path(), index.kinds()).unwrap();
    let (_stop, stopped) = channel();
    let store = stage.store().clone();
    let mut indexer = Indexer::new(store, index, folder, stage.options, stopped).unwrap();
    indexer.load_segments();
    while indexer.do_upkeep(NOW) {}
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "segment"))
        .collect();
    paths.sort();
    contents(&paths)
}

fn settle_into_files(stage: &mut Stage) {
    stage.restart_after(|_| {});
    stage.settle();
}

fn wait_for_the_promise(stage: &mut Stage) {
    for _ in 0..HOURS_PROMISED {
        stage.now += HOUR;
        stage.purge();
    }
}

#[test]
fn 消去の完了から_1_日のうちに_ファイルのバイト列から語が無くなる() {
    let mut stage = Stage::new(one_segment());
    store_mixed(&stage, 20);
    settle_into_files(&mut stage);
    let gram = SMALLEST_GRAM_OF_SECRET.to_le_bytes();
    assert!(files_mention(&stage, SECRET) && files_contain(&stage, &gram));

    vanish(&stage, LEAVING);
    stage.settle_without_loading();
    assert!(stage.find(SECRET).is_empty());
    assert!(files_mention(&stage, SECRET) && files_contain(&stage, &gram));

    wait_for_the_promise(&mut stage);
    assert_eq!(stage.segment_paths().len(), 1);
    for part in ["あ", "いこ", SECRET] {
        assert!(!files_mention(&stage, part), "{part}");
    }
    assert!(!files_contain(&stage, &gram));
    assert!(contents(&stage.segment_paths()) == built_from_scratch(&stage));
    assert_eq!(stage.find("サボテン").len(), 20);
}

#[test]
fn 保存層から消えた原因によらず_同じ仕組みで取り除く() {
    type Removal = fn(&Stage, &Event);
    let causes: [(&str, Removal); 6] = [
        ("削除依頼", |stage, secret| {
            let outcome = stage.write(&deletion_of(LEAVING, secret));
            assert_eq!(outcome, WriteOutcome::Stored);
            clean_all(stage, NOW);
        }),
        ("置き換え", |stage, _| {
            let newer = signed(LEAVING, 20, 30023, &[["d", "x"]], "新しい記事");
            assert_eq!(stage.write(&newer), WriteOutcome::Replaced);
            clean_all(stage, NOW);
        }),
        ("期限切れ", |stage, _| clean_all(stage, NOW + 10)),
        ("消去依頼", |stage, _| vanish(stage, LEAVING)),
        ("イベントの禁止", |stage, secret| {
            assert!(stage.store().erase_event(&secret.id).unwrap());
            clean_all(stage, NOW);
        }),
        ("公開鍵の禁止", |stage, secret| {
            assert!(stage.store().erase_author(&secret.pubkey, &[]).unwrap());
            clean_all(stage, NOW);
        }),
    ];
    let expiration = (NOW + 10).to_string();
    for (cause, remove) in causes {
        let mut stage = Stage::new(one_segment());
        let mut tags = vec![["d", "x"]];
        if cause == "期限切れ" {
            tags.push(["expiration", &expiration]);
        }
        let secret = signed(LEAVING, 10, 30023, &tags, SECRET);
        store_all(&stage, &[note(1, "サボテン"), secret.clone()]);
        settle_into_files(&mut stage);
        assert!(files_mention(&stage, SECRET), "{cause}");
        remove(&stage, &secret);
        stage.settle_without_loading();
        wait_for_the_promise(&mut stage);
        assert!(!files_mention(&stage, SECRET), "{cause}");
        assert_eq!(stage.find("サボテン").len(), 1, "{cause}");
    }
}

#[test]
fn 再起動を繰り返しても_前回の検査から数えた時間で取り除く() {
    let mut stage = Stage::new(one_segment());
    store_mixed(&stage, 5);
    settle_into_files(&mut stage);
    vanish(&stage, LEAVING);
    for hour in 1..=HOURS_PROMISED {
        stage.now += HOUR;
        stage.restart_after(|_| {});
        stage.settle();
        let is_due = hour * HOUR >= INSPECT_AFTER_SECS;
        assert_eq!(
            files_mention(&stage, SECRET),
            hour * HOUR <= INSPECT_AFTER_SECS
        );
        assert!(stage.purge() == 0 || is_due, "{hour} 時間後");
    }
    assert!(!files_mention(&stage, SECRET));
}

#[test]
fn 検査の記録が無いか読めなければ_すぐに検査する() {
    let losses: [fn(&PathBuf); 3] = [
        |path| std::fs::remove_file(path).unwrap(),
        |path| std::fs::write(path, b"\xFF\xFE").unwrap(),
        |path| std::fs::write(path, b"").unwrap(),
    ];
    for lose in losses {
        let mut stage = Stage::new(one_segment());
        store_mixed(&stage, 5);
        settle_into_files(&mut stage);
        vanish(&stage, LEAVING);
        stage.restart_after(|stage| lose(&stage.dir.path().join("search/inspections")));
        stage.settle();
        assert!(files_mention(&stage, SECRET));
        assert!(stage.purge() > 0);
        assert!(!files_mention(&stage, SECRET));
    }
}

#[test]
fn 消えたイベントが無ければ_イベントもセグメントも読み直さない() {
    let mut stage = Stage::new(one_segment());
    let reaction = signed(AUTHOR, 1, 7, &[], "+");
    store_all(&stage, &[note(1, "サボテン"), reaction.clone()]);
    settle_into_files(&mut stage);
    let paths = stage.segment_paths();
    let before = contents(&paths);
    for _ in 0..3 {
        stage.now += INSPECT_AFTER_SECS;
        assert_eq!(stage.purge(), 0);
    }

    stage.write(&deletion_of(AUTHOR, &reaction));
    clean_all(&stage, NOW);
    stage.settle_without_loading();
    assert_eq!(stage.purge(), 0);
    stage.now += INSPECT_AFTER_SECS;
    assert_eq!(stage.purge(), 1);
    assert_eq!(stage.segment_paths(), paths);
    assert!(contents(&paths) == before);
}

#[test]
fn 検査は規定の件数ずつ進め_途中で新しいイベントを追加できる() {
    let mut stage = Stage::new(one_segment());
    let events: Vec<Event> = (0..2_100).map(|n| note(n, "サボテン")).collect();
    store_all(&stage, &events);
    settle_into_files(&mut stage);
    stage.write(&deletion_of(AUTHOR, &events[2_050]));
    clean_all(&stage, NOW);
    stage.now += INSPECT_AFTER_SECS;
    let now = stage.now;
    let paths = stage.segment_paths();
    assert!(stage.indexer().purge_some(now));
    assert_eq!(stage.segment_paths(), paths);
    stage.write(&note(3_000, "検査の途中に届いた投稿"));
    stage.settle_without_loading();
    assert_eq!(stage.find("検査の途中").len(), 1);
    assert!(stage.indexer().purge_some(now));
    stage.settle_without_loading();
    assert_ne!(stage.segment_paths(), paths);
    assert_eq!(stage.purge(), 0);
}

#[test]
fn 検査の途中で_調べ終えたイベントが消えても_次の検査で取り除く() {
    let mut stage = Stage::new(one_segment());
    let mut events: Vec<Event> = (1..2_100).map(|n| note(n, "サボテン")).collect();
    let secret = signed(LEAVING, 0, 1, &[], SECRET);
    events.insert(0, secret);
    let reaction = signed(AUTHOR, 1, 7, &[], "+");
    events.push(reaction.clone());
    store_all(&stage, &events);
    settle_into_files(&mut stage);
    stage.write(&deletion_of(AUTHOR, &reaction));
    clean_all(&stage, NOW);
    stage.now += INSPECT_AFTER_SECS;
    let now = stage.now;
    assert!(stage.indexer().purge_some(now));
    vanish(&stage, LEAVING);
    assert_eq!(stage.purge(), 1);
    assert!(files_mention(&stage, SECRET));
    stage.now += INSPECT_AFTER_SECS;
    stage.purge();
    assert!(!files_mention(&stage, SECRET));
}

#[test]
fn 書き直すのは_1_回に_1_個で_古いファイルを使う問い合わせが終わるまで次へ進まない() {
    let mut stage = Stage::new(IndexerOptions {
        serials_per_segment: 10,
        ..one_segment()
    });
    store_mixed(&stage, 10);
    settle_into_files(&mut stage);
    let paths = stage.segment_paths();
    assert_eq!(paths.len(), 2);
    vanish(&stage, LEAVING);
    stage.now += INSPECT_AFTER_SECS;

    let in_use = stage.index.view();
    assert_eq!(stage.purge(), 1);
    assert_eq!(stage.segment_paths().len(), 3);
    assert!(paths.iter().all(|path| path.exists()));
    drop(in_use);
    stage.settle_without_loading();
    assert_eq!(stage.purge(), 1);
    assert_eq!(stage.segment_paths().len(), 2);
    assert!(paths.iter().all(|path| !path.exists()));
    assert!(!files_mention(&stage, SECRET));
}

#[test]
fn 書き直しと並行する検索の結果に_重複も欠落も無い() {
    let mut stage = Stage::new(IndexerOptions {
        serials_per_segment: 10,
        ..one_segment()
    });
    store_mixed(&stage, 30);
    settle_into_files(&mut stage);
    vanish(&stage, LEAVING);
    let expected = stage.expected(&search_for("サボテン"));
    assert_eq!(expected.len(), 30);
    let later = NOW + INSPECT_AFTER_SECS;
    let mut indexer = stage.indexer.take().unwrap();
    let found = stage.search_in_steps(vec![search_for("サボテン")], 1, || {
        indexer.purge_some(later);
        indexer.do_upkeep(later);
    });
    assert_eq!(found, expected);
    stage.indexer = Some(indexer);
    stage.now = later;
    stage.settle_without_loading();
    stage.purge();
    assert!(!files_mention(&stage, SECRET));
}

#[test]
fn 書き直しの途中で止めても_元のファイルが残り_次の起動でやり直す() {
    let mut stage = Stage::new(one_segment());
    let kanji = |from: u32| (from..from + 20).filter_map(|n| char::from_u32(0x4E00 + n));
    let events: Vec<Event> = (0..100)
        .map(|n| signed(AUTHOR, n.into(), 1, &[], &kanji(n * 20).collect::<String>()))
        .chain([signed(LEAVING, 1, 1, &[], SECRET)])
        .collect();
    store_all(&stage, &events);
    settle_into_files(&mut stage);
    vanish(&stage, LEAVING);
    stage.settle_without_loading();
    stage.now += INSPECT_AFTER_SECS;
    let now = stage.now;
    let paths = stage.segment_paths();
    let before = contents(&paths);
    stage.stop.send(()).unwrap();
    assert!(stage.indexer().purge_some(now));
    assert_eq!(stage.segment_paths(), paths);
    assert!(contents(&paths) == before);

    stage.restart_after(|_| {});
    stage.settle();
    assert!(files_mention(&stage, SECRET));
    stage.purge();
    assert!(!files_mention(&stage, SECRET));
    let first_words: String = kanji(0).collect();
    assert_eq!(stage.find(&first_words).len(), 1);
}

#[test]
fn 古いファイルを削除する前に止まっても_新しい方を使い_壊れていれば古い方から作り直す() {
    for is_newer_damaged in [false, true] {
        let mut stage = Stage::new(one_segment());
        store_mixed(&stage, 5);
        settle_into_files(&mut stage);
        let old = stage.segment_paths();
        let old_contents = contents(&old);
        vanish(&stage, LEAVING);
        stage.now += INSPECT_AFTER_SECS;
        stage.purge();
        let new = stage.segment_paths();
        assert!(new.len() == 1 && new != old);

        stage.restart_after(|_| {
            std::fs::write(&old[0], &old_contents[0]).unwrap();
            if is_newer_damaged {
                damage(&new[0]);
            }
        });
        stage.settle();
        assert!(!new[0].exists() || !old[0].exists());
        assert_eq!(files_mention(&stage, SECRET), is_newer_damaged);
        stage.purge();
        assert!(!files_mention(&stage, SECRET));
        assert_eq!(stage.find("サボテン").len(), 5);
    }
}

#[test]
fn メモリ上にある間に消えたイベントの語は_書き出すファイルに含めない() {
    let mut stage = Stage::new(IndexerOptions {
        serials_per_segment: 12,
        ..one_segment()
    });
    stage.settle();
    store_mixed(&stage, 5);
    stage.settle_without_loading();
    assert_eq!(stage.find(SECRET).len(), 5);
    vanish(&stage, LEAVING);
    assert!(stage.segment_paths().is_empty());
    store_all(&stage, &[note(100, "最後の投稿")]);
    stage.settle_without_loading();
    assert_eq!(stage.segment_paths().len(), 1);
    assert!(!files_mention(&stage, SECRET));
    assert_eq!(stage.find("サボテン").len(), 5);
    assert_eq!(stage.find("最後の投稿").len(), 1);
}

#[test]
fn 削除できなかった古いファイルは_後でもう一度削除する() {
    let mut stage = Stage::new(one_segment());
    store_mixed(&stage, 5);
    settle_into_files(&mut stage);
    let used = stage.segment_paths();
    let left_behind = used[0].with_file_name("00000000000000000002-00000000000000000005.segment");
    stage.restart_after(|_| std::fs::create_dir(&left_behind).unwrap());
    stage.settle();
    assert!(left_behind.exists());
    std::fs::remove_dir(&left_behind).unwrap();
    std::fs::copy(&used[0], &left_behind).unwrap();
    stage.settle_without_loading();
    assert!(left_behind.exists());
    stage.indexer().retry_now();
    stage.settle_without_loading();
    assert_eq!(stage.segment_paths(), used);
}
