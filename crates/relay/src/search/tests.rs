mod purge;

use std::ops::ControlFlow;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Sender, channel};

use sabotenic_proto::signing::SigningKey;
use sabotenic_proto::{Event, EventView, Filter, Id};
use sabotenic_search::{NormalizedText, Query as Terms};
use sabotenic_store::{
    Query as StoreQuery, ReadRules, Readers, Store, StoreOptions, Viewer, WriteOutcome,
};

use super::content_of;
use super::folder::Folder;
use super::index::SearchIndex;
use super::indexer::{Growing, Indexer, IndexerOptions, Reading};
use super::merge_choice::SEGMENTS_PER_MERGE;
use super::query::SearchQuery;
use crate::test_support::{TemporaryDir, temporary_dir};

const NOW: u64 = 1_000_000;
const KINDS: [u16; 2] = [1, 30023];
const WORDS: [&str; 12] = [
    "東京",
    "京都",
    "東京都",
    "天気",
    "リレー",
    "relay",
    "Nostr",
    "サボテン",
    "cactus",
    "猫",
    "は",
    "が",
];

struct Random(u64);

impl Random {
    fn below(&mut self, most: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) as usize % most
    }

    fn words(&mut self, count: usize) -> String {
        let words: Vec<&str> = (0..count).map(|_| WORDS[self.below(WORDS.len())]).collect();
        words.join(if self.below(2) == 0 { "" } else { " " })
    }
}

struct Stage {
    store: Option<Store>,
    index: Arc<SearchIndex>,
    indexer: Option<Indexer>,
    stop: Sender<()>,
    options: IndexerOptions,
    viewer: Viewer,
    now: u64,
    dir: TemporaryDir,
}

fn small_segments() -> IndexerOptions {
    IndexerOptions {
        memory_bytes: 256 * 1024,
        serials_per_segment: 20,
        sync_store_first: true,
    }
}

impl Stage {
    fn new(options: IndexerOptions) -> Self {
        let dir = temporary_dir();
        let (store, index, indexer, stop) = open(&dir, options);
        Self {
            store: Some(store),
            index,
            indexer: Some(indexer),
            stop,
            options,
            viewer: Viewer::default(),
            now: NOW,
            dir,
        }
    }

    fn restart_after(&mut self, change: impl FnOnce(&Self)) {
        self.indexer = None;
        self.index = Arc::new(SearchIndex::new(Vec::new(), 1));
        self.store = None;
        change(self);
        let (store, index, indexer, stop) = open(&self.dir, self.options);
        self.store = Some(store);
        self.index = index;
        self.indexer = Some(indexer);
        self.stop = stop;
    }

    fn store(&self) -> &Store {
        self.store.as_ref().unwrap()
    }

    fn indexer(&mut self) -> &mut Indexer {
        self.indexer.as_mut().unwrap()
    }

    fn write(&self, event: &Event) -> WriteOutcome {
        let mut json = Vec::new();
        event.write_json(&mut json);
        let written = self
            .store()
            .write_batch([(event, &json[..])], NOW, usize::MAX);
        written.unwrap().outcomes[0]
    }

    fn write_notes(&self, contents: &[&str]) {
        for (n, content) in (0..).zip(contents) {
            assert_eq!(self.write(&note(n, content)), WriteOutcome::Stored);
        }
    }

    fn settle(&mut self) {
        self.indexer().load_segments();
        self.settle_without_loading();
    }

    fn settle_without_loading(&mut self) {
        let now = self.now;
        self.indexer().keep_up();
        while self.indexer().do_upkeep(now) {
            self.indexer().keep_up();
        }
    }

    fn purge(&mut self) -> usize {
        let now = self.now;
        let mut steps = 0;
        while self.indexer().purge_some(now) {
            self.settle_without_loading();
            steps += 1;
        }
        steps
    }

    fn segment_paths(&self) -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> = std::fs::read_dir(self.dir.path().join("search"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "segment"))
            .collect();
        paths.sort();
        paths
    }

    fn search(&self, filters: Vec<Filter>) -> Vec<Id> {
        self.search_in_steps(filters, usize::MAX, || {})
    }

    fn search_in_steps(
        &self,
        filters: Vec<Filter>,
        budget: usize,
        mut between_steps: impl FnMut(),
    ) -> Vec<Id> {
        let (searches, mut plain): (Vec<_>, Vec<_>) = filters
            .into_iter()
            .partition(|filter| filter.search.is_some());
        let mut search =
            SearchQuery::new(&self.index, searches, self.viewer.clone(), NOW, &mut plain);
        let mut query = StoreQuery::for_viewer(plain, NOW, self.viewer.clone());
        let mut ids = Vec::new();
        let mut on_event = |record: &sabotenic_store::Record<'_>| {
            ids.push(*record.id());
            ControlFlow::Continue(())
        };
        let store = self.store();
        while !query.is_done() {
            store.query_step(&mut query, budget, &mut on_event).unwrap();
            between_steps();
        }
        while !search.is_done() {
            search.step(store, &query, budget, &mut on_event).unwrap();
            between_steps();
        }
        ids
    }

    fn find(&self, text: &str) -> Vec<String> {
        let found = self.search(vec![search_for(text)]);
        found.iter().map(|id| self.content(id)).collect()
    }

    fn content(&self, id: &Id) -> String {
        let mut found = None;
        let filter = Filter {
            ids: Some(vec![*id]),
            ..Filter::default()
        };
        self.store()
            .query_all(vec![filter], NOW, |record| {
                found = Some(content_of(record.json()).unwrap().into_owned());
                ControlFlow::Break(())
            })
            .unwrap();
        found.unwrap()
    }

    fn expected(&self, filter: &Filter) -> Vec<Id> {
        let terms = Terms::parse(filter.search.as_deref().unwrap());
        let snapshot = self.store().snapshot().unwrap();
        let mut serials: Vec<u64> = snapshot
            .serials(0..u64::MAX)
            .unwrap()
            .map(|serial| serial.unwrap())
            .collect();
        serials.reverse();
        let limit = usize::try_from(filter.limit.unwrap_or(u64::MAX)).unwrap_or(usize::MAX);
        serials
            .iter()
            .filter_map(|serial| snapshot.record(*serial).unwrap())
            .filter(|record| KINDS.contains(&record.kind()) && filter.matches(record))
            .filter(|record| {
                let content = content_of(record.json()).unwrap();
                terms.matches(&NormalizedText::new(&content))
            })
            .take(limit)
            .map(|record| *record.id())
            .collect()
    }
}

fn open(
    dir: &TemporaryDir,
    options: IndexerOptions,
) -> (Store, Arc<SearchIndex>, Indexer, Sender<()>) {
    let store = Store::open(dir.path(), &StoreOptions::new(16 * 1024 * 1024)).unwrap();
    let index = Arc::new(SearchIndex::new(KINDS.to_vec(), 1_000));
    let folder = Folder::open(&dir.path().join("search"), index.kinds()).unwrap();
    let (stop, stopped) = channel();
    let indexer = Indexer::new(store.clone(), Arc::clone(&index), folder, options, stopped);
    (store, index, indexer.unwrap(), stop)
}

fn note(created_at: u64, content: &str) -> Event {
    SigningKey::from_seed(1).sign_event(created_at, 1, vec![], content)
}

fn deletion_of(author: u64, event: &Event) -> Event {
    let target = vec!["e".to_owned(), sabotenic_proto::hex::encode(&event.id)];
    SigningKey::from_seed(author).sign_event(NOW, 5, vec![target], "")
}

fn search_for(text: &str) -> Filter {
    Filter {
        search: Some(text.to_owned()),
        ..Filter::default()
    }
}

#[test]
fn 受付時に求める検索のメモリの見積もりは_実行時に計上する量を下回らない() {
    let stage = Stage::new(small_segments());
    let limited = |text: &str, limit| Filter {
        limit: Some(limit),
        ..search_for(text)
    };
    for filters in [
        vec![search_for("東京 天気")],
        vec![limited("relay", 10), limited("language:ja", 5)],
        vec![limited("relay", 0), Filter::default()],
    ] {
        let at_admission = SearchQuery::most_memory(&stage.index, &filters);
        let search = SearchQuery::new(
            &stage.index,
            filters,
            Viewer::default(),
            NOW,
            &mut Vec::new(),
        );
        assert!(at_admission >= search.memory_estimate());
        assert!(at_admission > 0);
    }
}

#[test]
fn 長文が続くと_規定の量を読むごとにスナップショットを取り直す() {
    let mut stage = Stage::new(small_segments());
    let long = "同じ文の繰り返し".repeat(5_000);
    stage.write_notes(&[long.as_str(); 20]);
    let mut growing = Growing::starting_at(1);
    let first = stage.indexer().index_some(&mut growing, None).unwrap();
    assert_eq!((first, growing.serials.end), (Reading::Paused, 10));
    let mut snapshots = 1;
    while stage.indexer().index_some(&mut growing, None).unwrap() == Reading::Paused {
        snapshots += 1;
    }
    assert_eq!((snapshots, growing.serials.end), (2, 21));
}

#[test]
fn 語の種類が多い長文は_登録した先頭の範囲に一致するときだけ見つかる() {
    let mut stage = Stage::new(IndexerOptions {
        memory_bytes: 16 * 1024 * 1024,
        ..small_segments()
    });
    stage.settle();
    let kanji: String = (0..30_000)
        .filter_map(|n| char::from_u32(0x4E00 + n * 7919 % 20_000))
        .collect();
    stage.write_notes(&[&format!("はじめ{kanji}おわり"), "おわり"]);
    stage.settle_without_loading();
    assert_eq!(stage.find("はじめ").len(), 1);
    assert_eq!(stage.find("おわり"), ["おわり"]);
    assert_eq!(stage.expected(&search_for("おわり")).len(), 2);
}

#[test]
fn 書き出しとマージと再構築を繰り返しても総当たり結果と一致する() {
    for seed in 1..=4 {
        let mut random = Random(seed);
        let mut stage = Stage::new(IndexerOptions {
            memory_bytes: [64, 256][seed as usize % 2] * 1024,
            ..small_segments()
        });
        stage.settle();
        let mut events: Vec<(u64, Event)> = Vec::new();
        for round in 0..40u64 {
            for _ in 0..random.below(25) {
                let kind = [1, 1, 1, 30023, 7, 0][random.below(6)];
                let author = 1 + random.below(3) as u64;
                let tags = vec![vec!["d".to_owned(), random.below(9).to_string()]];
                let created_at = random.below(1000) as u64;
                let count = 1 + random.below(5);
                let key = SigningKey::from_seed(author);
                let event = key.sign_event(created_at, kind, tags, random.words(count));
                stage.write(&event);
                events.push((author, event));
            }
            if !events.is_empty() && random.below(3) == 0 {
                let (author, target) = &events[random.below(events.len())];
                stage.write(&deletion_of(*author, target));
            }
            match random.below(6) {
                0 => {
                    stage.restart_after(|stage| {
                        let paths = stage.segment_paths();
                        if !paths.is_empty() && seed % 2 == 0 {
                            damage(&paths[round as usize % paths.len()]);
                        }
                    });
                    stage.settle();
                }
                1 => {
                    stage.store().clean_up(NOW, usize::MAX).unwrap();
                    stage.settle_without_loading();
                }
                _ => stage.settle_without_loading(),
            }

            let mut filter = search_for(&random.words(2).replace(' ', "　"));
            if random.below(3) == 0 {
                filter.authors = Some(vec![SigningKey::from_seed(2).pubkey()]);
            }
            if random.below(3) == 0 {
                filter.since = Some(500);
            }
            if random.below(3) == 0 {
                filter.limit = Some(3);
            }
            let expected = stage.expected(&filter);
            let budget = [1, 7, 300, usize::MAX][random.below(4)];
            let found = stage.search_in_steps(vec![filter.clone()], budget, || {});
            assert_eq!(found, expected, "seed {seed} round {round} {filter:?}");
        }
        assert!(stage.segment_paths().len() < 20, "{}", events.len());
    }
}

fn damage(path: &PathBuf) {
    let mut bytes = std::fs::read(path).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 0x10;
    std::fs::write(path, bytes).unwrap();
}

#[test]
fn 書き出す前の分も_書き出したあとの分も_続けて見つかる() {
    let mut stage = Stage::new(IndexerOptions {
        serials_per_segment: 3,
        ..small_segments()
    });
    stage.settle();
    stage.write_notes(&["猫 1", "犬 2", "猫 3", "猫 4", "犬 5", "猫 6", "猫 7"]);
    stage.indexer().keep_up();
    assert!(stage.segment_paths().is_empty());
    assert_eq!(stage.index.view().memories.len(), 2);
    assert_eq!(stage.find("猫"), ["猫 6", "猫 4", "猫 3", "猫 1"]);
    stage.settle_without_loading();
    assert_eq!(stage.segment_paths().len(), 2);
    assert_eq!(stage.index.view().memories.len(), 1);
    assert_eq!(stage.find("猫"), ["猫 7", "猫 6", "猫 4", "猫 3", "猫 1"]);
}

#[test]
fn クエリ途中でセグメントが書き出し_マージされても重複も欠落も無い() {
    let mut stage = Stage::new(IndexerOptions {
        serials_per_segment: 10,
        ..small_segments()
    });
    let contents: Vec<String> = (0..200).map(|n| format!("猫 {n}")).collect();
    let contents: Vec<&str> = contents.iter().map(String::as_str).collect();
    stage.write_notes(&contents);
    let expected = stage.expected(&search_for("猫"));
    assert_eq!(expected.len(), 200);
    stage.settle();
    let segments_before = stage.segment_paths().len();
    stage.write_notes(&["あとから届いた猫"]);

    let mut indexer = stage.indexer.take().unwrap();
    let found = stage.search_in_steps(vec![search_for("猫")], 1, || {
        indexer.keep_up();
        indexer.do_upkeep(NOW);
    });
    assert_eq!(found, expected);
    stage.indexer = Some(indexer);
    assert!(segments_before < 20, "{segments_before}");
}

#[test]
fn 止めている間に届いた分を_次に開いたときに続きから足す() {
    let mut stage = Stage::new(small_segments());
    stage.settle();
    stage.write_notes(&["猫 1", "犬 2"]);
    stage.settle_without_loading();
    assert_eq!(stage.find("猫"), ["猫 1"]);
    assert!(stage.segment_paths().is_empty());

    stage.restart_after(|_| {});
    assert!(stage.find("猫").is_empty());
    stage.write(&note(9, "起動の直後の猫"));
    stage.settle();
    assert_eq!(stage.find("猫"), ["起動の直後の猫", "猫 1"]);
    assert_eq!(stage.segment_paths().len(), 1);

    stage.restart_after(|stage| {
        let store = Store::open(stage.dir.path(), &StoreOptions::new(16 * 1024 * 1024)).unwrap();
        let event = note(10, "索引を止めている間の猫");
        let mut json = Vec::new();
        event.write_json(&mut json);
        let written = store.write_batch([(&event, &json[..])], NOW, usize::MAX);
        assert_eq!(written.unwrap().outcomes, [WriteOutcome::Stored]);
    });
    stage.settle();
    assert_eq!(
        stage.find("猫"),
        ["索引を止めている間の猫", "起動の直後の猫", "猫 1"]
    );
}

#[test]
fn 破損セグメントのみを破棄し_該当範囲を再構築する() {
    let mut stage = Stage::new(IndexerOptions {
        serials_per_segment: 2,
        ..small_segments()
    });
    let contents = ["猫 1", "犬 2", "猫 3", "犬 4", "猫 5", "犬 6"];
    stage.write_notes(&contents);
    stage.settle();
    let paths = stage.segment_paths();
    assert_eq!(paths.len(), 3);
    let whole = std::fs::read(&paths[1]).unwrap();

    let damages: [fn(&PathBuf); 4] = [
        damage,
        |path| std::fs::write(path, b"").unwrap(),
        |path| std::fs::write(path, b"SBTNSRCH").unwrap(),
        |path| std::fs::remove_file(path).unwrap(),
    ];
    for damage in damages {
        stage.restart_after(|_| damage(&paths[1]));
        stage.settle();
        assert_eq!(stage.find("猫"), ["猫 5", "猫 3", "猫 1"]);
        assert_eq!(stage.find("犬"), ["犬 6", "犬 4", "犬 2"]);
        assert_eq!(stage.segment_paths(), paths);
        assert_eq!(std::fs::read(&paths[1]).unwrap(), whole);
    }

    stage.restart_after(|_| {
        std::fs::copy(&paths[0], &paths[1]).unwrap();
    });
    stage.settle();
    assert_eq!(std::fs::read(&paths[1]).unwrap(), whole);
}

#[test]
fn 利用中に破損が判明したセグメントは除外してから再構築する() {
    let mut stage = Stage::new(IndexerOptions {
        serials_per_segment: 2,
        ..small_segments()
    });
    stage.write_notes(&["猫 1", "犬 2", "猫 3", "犬 4", "猫 5"]);
    stage.settle();
    let reason = sabotenic_search::SegmentError::Corrupt("テスト");
    stage.index.view().segments[1].mark_broken(reason);
    assert_eq!(stage.find("猫"), ["猫 5", "猫 1"]);
    stage.settle_without_loading();
    assert_eq!(stage.find("猫"), ["猫 5", "猫 3", "猫 1"]);
    assert!(
        stage
            .index
            .view()
            .segments
            .iter()
            .all(|file| !file.is_broken())
    );
}

#[test]
fn ストア末尾より先のセグメントとマージ済みの元セグメントはオープン時に削除する() {
    let mut stage = Stage::new(IndexerOptions {
        serials_per_segment: 4,
        ..small_segments()
    });
    stage.write_notes(&["猫 1", "犬 2", "猫 3", "犬 4"]);
    stage.settle();
    let paths = stage.segment_paths();
    assert_eq!(paths.len(), 1);
    let with_name = |serials: &str| paths[0].with_file_name(format!("{serials}.segment"));
    let from_the_future = with_name("00000000000000000005-00000000000000000009");
    let inside = with_name("00000000000000000002-00000000000000000005");
    stage.restart_after(|_| {
        std::fs::copy(&paths[0], &from_the_future).unwrap();
        std::fs::copy(&paths[0], &inside).unwrap();
    });
    stage.settle();
    assert_eq!(stage.segment_paths(), paths);
    assert_eq!(stage.find("猫"), ["猫 3", "猫 1"]);
}

#[test]
fn 書き出し不能時もメモリインデックスで応答し_サイズ上限を超えない() {
    let mut stage = Stage::new(IndexerOptions {
        serials_per_segment: 2,
        ..small_segments()
    });
    stage.settle();
    stage.write_notes(&["猫 1", "猫 2", "猫 3", "猫 4", "猫 5"]);
    let folder = stage.dir.path().join("search");
    let first = "00000000000000000001-00000000000000000003.segment.unfinished";
    let obstacle = folder.join(first);
    std::fs::create_dir(&obstacle).unwrap();
    stage.settle_without_loading();
    assert!(stage.segment_paths().is_empty());
    assert_eq!(stage.find("猫"), ["猫 4", "猫 3", "猫 2", "猫 1"]);
    assert_eq!(stage.index.view().memories.len(), 2);

    std::fs::remove_dir(&obstacle).unwrap();
    stage.indexer().retry_now();
    stage.settle_without_loading();
    assert_eq!(stage.find("猫").len(), 5);
    assert_eq!(stage.segment_paths().len(), 2);
}

fn merge_while_writing(stage: &mut Stage, random: &mut Random, segments_during_merge: usize) {
    let write_segment = |stage: &Stage, random: &mut Random| {
        for _ in 0..stage.options.serials_per_segment {
            let content: String = (0..100)
                .filter_map(|_| char::from_u32(0x4E00 + random.below(20_000) as u32))
                .collect();
            assert_eq!(stage.write(&note(1, &content)), WriteOutcome::Stored);
        }
    };
    for written in 1..=SEGMENTS_PER_MERGE {
        write_segment(stage, random);
        stage.indexer().keep_up();
        assert!(stage.indexer().do_upkeep(NOW));
        assert_eq!(stage.segment_paths().len(), written);
    }
    for _ in 0..segments_during_merge {
        write_segment(stage, random);
    }
    assert!(stage.indexer().do_upkeep(NOW));
    assert_eq!(
        stage.index.view().segments.len(),
        1 + segments_during_merge,
        "マージの途中で書き出していない"
    );
}

#[test]
fn マージの途中で何度書き出しても_書き出し済みのメモリインデックスは残らない() {
    for segments_during_merge in [1, 6] {
        let mut stage = Stage::new(small_segments());
        stage.settle();
        merge_while_writing(&mut stage, &mut Random(1), segments_during_merge);
        assert_eq!(stage.indexer().retired_memories(), 0);
    }
}

#[test]
fn 検索が参照しているメモリインデックスだけが残り_手放した後の次の段で解放する() {
    let mut stage = Stage::new(small_segments());
    stage.settle();
    let of_a_running_search = stage.index.view();
    merge_while_writing(&mut stage, &mut Random(1), 6);
    assert_eq!(of_a_running_search.memories.len(), 1);
    assert_eq!(stage.indexer().retired_memories(), 1);
    drop(of_a_running_search);
    stage.indexer().do_upkeep(NOW);
    assert_eq!(stage.indexer().retired_memories(), 0);
}

#[test]
fn マージ時に削除済みイベントを取り除く() {
    let mut stage = Stage::new(IndexerOptions {
        serials_per_segment: 1,
        ..small_segments()
    });
    stage.settle();
    let events: Vec<Event> = (0..7).map(|n| note(n, &format!("猫 {n}"))).collect();
    for event in &events {
        stage.write(event);
    }
    stage.settle_without_loading();
    assert_eq!(stage.segment_paths().len(), 7);
    stage.write(&deletion_of(1, &events[2]));
    assert_eq!(stage.find("猫").len(), 6);
    stage.settle_without_loading();
    assert_eq!(stage.segment_paths().len(), 1);
    let view = stage.index.view();
    assert_eq!(view.segments[0].segment().unwrap().len(), 6);
    assert_eq!(view.segments[0].serials(), &(1..9));
}

#[test]
fn 件数の上限は新しく保存した順に数え_ほかの条件に合わない候補は数えない() {
    let mut stage = Stage::new(small_segments());
    stage.settle();
    for (created_at, author, content) in [
        (50, 1, "猫 1"),
        (40, 2, "猫 2"),
        (30, 1, "犬 3"),
        (20, 1, "猫 4"),
        (10, 2, "猫 5"),
    ] {
        let event = SigningKey::from_seed(author).sign_event(created_at, 1, vec![], content);
        stage.write(&event);
    }
    stage.settle_without_loading();
    assert_eq!(stage.find("猫"), ["猫 5", "猫 4", "猫 2", "猫 1"]);
    let with = |limit, author: Option<u64>| {
        let filter = Filter {
            authors: author.map(|seed| vec![SigningKey::from_seed(seed).pubkey()]),
            limit: Some(limit),
            ..search_for("猫")
        };
        let found = stage.search(vec![filter]);
        let contents: Vec<String> = found.iter().map(|id| stage.content(id)).collect();
        contents
    };
    assert_eq!(with(2, None), ["猫 5", "猫 4"]);
    assert_eq!(with(2, Some(1)), ["猫 4", "猫 1"]);
    assert_eq!(with(1, Some(2)), ["猫 5"]);
    assert!(with(0, None).is_empty());
}

#[test]
fn 確認する候補の数の上限に達したら_そこまでの結果で終わる() {
    let mut stage = Stage::new(small_segments());
    stage.settle();
    let contents: Vec<String> = (0..100).map(|n| format!("猫 {n}")).collect();
    let contents: Vec<&str> = contents.iter().map(String::as_str).collect();
    stage.write_notes(&contents);
    stage.settle_without_loading();
    assert_eq!(stage.find("猫").len(), 100);
    let old_ones = Filter {
        until: Some(9),
        ..search_for("猫")
    };
    assert_eq!(stage.search(vec![old_ones.clone()]).len(), 10);

    let limited = SearchIndex::new(KINDS.to_vec(), 95);
    let view = stage.index.view();
    limited.update(|fresh| *fresh = (*view).clone());
    stage.index = Arc::new(limited);
    assert_eq!(stage.search(vec![old_ones]).len(), 5);
}

#[test]
fn 語の無い検索は_対象の_kind_だけを_ほかの条件で引く() {
    let mut stage = Stage::new(small_segments());
    stage.settle();
    let key = SigningKey::from_seed(1);
    let note = key.sign_event(10, 1, vec![], "本文");
    let reaction = key.sign_event(20, 7, vec![], "+");
    let empty = key.sign_event(30, 1, vec![], "");
    for event in [&note, &reaction, &empty] {
        stage.write(event);
    }
    stage.settle_without_loading();
    for text in ["", " 　", "include:spam language:ja"] {
        assert_eq!(stage.search(vec![search_for(text)]), [empty.id, note.id]);
        let newest = Filter {
            limit: Some(1),
            ..search_for(text)
        };
        assert_eq!(stage.search(vec![newest]), [empty.id]);
        let reactions = Filter {
            kinds: Some(vec![7]),
            ..search_for(text)
        };
        assert!(stage.search(vec![reactions]).is_empty());
    }
}

#[test]
fn 複数のフィルターに一致しても_1_回だけ返す() {
    let mut stage = Stage::new(small_segments());
    stage.settle();
    stage.write_notes(&["猫と犬", "猫", "犬", "鳥"]);
    stage.settle_without_loading();
    let newest_plain = Filter {
        limit: Some(2),
        ..Filter::default()
    };
    let filters = vec![search_for("猫"), newest_plain, search_for("犬")];
    let found = stage.search_in_steps(filters, 1, || {});
    let contents: Vec<String> = found.iter().map(|id| stage.content(id)).collect();
    assert_eq!(contents, ["鳥", "犬", "猫", "猫と犬"]);
}

#[test]
fn 対象の_kind_に制限があっても_読めないイベントを返さず_limit_にも数えない() {
    const OWN: u64 = 1;
    const OTHER: u64 = 2;
    let mut stage = Stage::new(small_segments());
    stage.settle();
    let articles_are_private = ReadRules::new([(30023, Readers::Author)]);
    let write = |created_at: u64, author, kind| {
        let tags = vec![vec!["d".to_owned(), created_at.to_string()]];
        let event = SigningKey::from_seed(author).sign_event(created_at, kind, tags, "猫");
        assert_eq!(stage.write(&event), WriteOutcome::Stored);
        event.id
    };
    let note = write(1, OTHER, 1);
    let own_article = write(2, OWN, 30023);
    let newest_note = write(3, OTHER, 1);
    write(4, OTHER, 30023);
    stage.settle_without_loading();

    let viewers = [
        (vec![], vec![newest_note, note]),
        (vec![OWN], vec![newest_note, own_article, note]),
    ];
    for (people, expected) in viewers {
        let pubkeys: Vec<_> = people
            .iter()
            .map(|seed| SigningKey::from_seed(*seed).pubkey())
            .collect();
        stage.viewer = Viewer::new(articles_are_private.clone(), &pubkeys);
        for text in ["猫", ""] {
            for limit in 1..=4 {
                let filter = Filter {
                    limit: Some(limit),
                    ..search_for(text)
                };
                let expected = &expected[..expected.len().min(limit as usize)];
                for budget in [1, usize::MAX] {
                    let found = stage.search_in_steps(vec![filter.clone()], budget, || {});
                    assert_eq!(found, expected, "{text:?} を {limit} 件まで");
                }
            }
        }
    }
}
