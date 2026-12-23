use std::io::Cursor;
use std::path::Path;

use proptest::collection::vec;
use proptest::prelude::*;
use proptest::sample::{Index, select};
use sabotenic_proto::signing::SigningKey;
use sabotenic_proto::{Event, EventView, Filter, Id, hex};
use sabotenic_store::{Progress, Query, ReadOnlyStore, StoreOptions, WriteOutcome};

use super::*;
use crate::commands::export::export;
use crate::commands::stop_flag::StopFlag;
use crate::config::Config;
use crate::moderation::{Decision, Moderation, State};
use crate::test_support::{TemporaryDir, temporary_dir, temporary_store};

const NOW: u64 = 1000;
const MAP_SIZE: usize = 16 * 1024 * 1024;

fn signed(author: u64, kind: u16, created_at: u64, tags: &[&[&str]], content: &str) -> Event {
    let tags = tags
        .iter()
        .map(|tag| tag.iter().map(|part| (*part).to_owned()).collect())
        .collect();
    SigningKey::from_seed(author).sign_event(created_at, kind, tags, content.to_owned())
}

fn json(event: &Event) -> Vec<u8> {
    let mut json = Vec::new();
    event.write_json(&mut json);
    json
}

fn lines<'e>(events: impl IntoIterator<Item = &'e Event>) -> Vec<u8> {
    let lines = events.into_iter().map(|event| {
        let mut line = json(event);
        line.push(b'\n');
        line
    });
    lines.collect::<Vec<_>>().concat()
}

fn default_import() -> Import {
    Import {
        limits: Limits::least(),
        threads: 3,
        max_line_bytes: 64 * 1024,
        budget: 128,
        now: NOW,
    }
}

fn small_import() -> Import {
    Import {
        budget: 16,
        ..default_import()
    }
}

type Reports = Vec<(u64, String)>;

fn try_run(
    import: Import,
    store: &Store,
    input: Vec<u8>,
) -> (Result<(), ImportError>, Tally, Reports) {
    let mut tally = Tally::default();
    let mut reports = Vec::new();
    let result = import.run(store, Cursor::new(input), &mut tally, |line, reason| {
        reports.push((line, reason.to_owned()));
    });
    (result, tally, reports)
}

fn run_with(import: Import, store: &Store, input: Vec<u8>) -> (Tally, Reports) {
    let (result, tally, reports) = try_run(import, store, input);
    result.unwrap();
    (tally, reports)
}

fn query(store: &Store, filter: Filter) -> Vec<(Id, Vec<u8>)> {
    let mut query = Query::new(vec![filter], NOW);
    let mut found = Vec::new();
    loop {
        let progress = store.query_step(&mut query, usize::MAX, |record| {
            found.push((*record.id(), record.json().to_vec()));
            std::ops::ControlFlow::Continue(())
        });
        if progress.unwrap() == Progress::Done {
            return found;
        }
    }
}

fn exported(store: Store, dir: &Path) -> (Store, Vec<u8>) {
    drop(store);
    let options = StoreOptions::new(MAP_SIZE);
    let read_only = ReadOnlyStore::open(dir, &options).unwrap();
    let mut output = Vec::new();
    export(
        &read_only,
        Filter::default(),
        NOW,
        &StopFlag::default(),
        |lines| {
            output.extend_from_slice(lines);
            Ok(())
        },
    )
    .unwrap();
    drop(read_only);
    (Store::open(dir, &options).unwrap(), output)
}

fn new_store() -> (Store, TemporaryDir) {
    temporary_store(MAP_SIZE)
}

#[test]
fn 不正な行は_行番号と理由を報告して飛ばす() {
    let good = signed(1, 1, 100, &[], "こんにちは");
    let mut wrong_id = signed(1, 1, 101, &[], "a");
    wrong_id.content = "b".to_owned();
    let mut wrong_signature = signed(1, 1, 102, &[], "a");
    wrong_signature.sig = good.sig;
    let last = signed(2, 1, 103, &[], "");
    let too_long = "x".repeat(2000);

    let mut input = Vec::new();
    input.extend(lines([&good]));
    input.extend(b"\n{\n");
    input.extend(lines([&wrong_id, &wrong_signature]));
    input.extend(format!("{too_long}\n").bytes());
    input.extend(b"\"\xff\"\n[]\r\n");
    input.extend(json(&last));

    let (store, _dir) = new_store();
    let import = Import {
        max_line_bytes: 1500,
        ..default_import()
    };
    let (tally, reports) = run_with(import, &store, input);
    let expected = [
        (3, "event is not valid JSON"),
        (4, "event id does not match its content"),
        (5, "event signature is invalid"),
        (6, "the line is longer than 1500 bytes"),
        (7, "event is not valid UTF-8"),
        (8, "event is not a JSON object"),
    ];
    assert_eq!(
        reports,
        expected.map(|(line, reason)| (line, reason.to_owned()))
    );
    assert_eq!(
        tally,
        Tally {
            stored: 2,
            invalid: 6,
            ..Tally::default()
        }
    );
    let stored = query(&store, Filter::default());
    assert_eq!(stored, [(last.id, json(&last)), (good.id, json(&good))]);
}

#[test]
fn 保存しなかったイベントは_理由ごとに数える() {
    let old = signed(1, 0, 100, &[], "old");
    let new = signed(1, 0, 101, &[], "new");
    let target = signed(1, 1, 100, &[], "");
    let request = signed(1, 5, 200, &[&["e", &hex::encode(&target.id)]], "");
    let expired = signed(1, 1, 100, &[&["expiration", "1000"]], "");
    let ephemeral = signed(1, 20_000, 100, &[], "");
    let note = signed(1, 1, 101, &[], "");
    let all = [
        &new, &old, &request, &target, &expired, &ephemeral, &note, &note,
    ];

    let (store, _dir) = new_store();
    let (tally, reports) = run_with(default_import(), &store, lines(all));
    let expected = Tally {
        stored: 3,
        already_stored: 1,
        superseded: 1,
        deleted: 1,
        expired: 1,
        ephemeral: 1,
        ..Tally::default()
    };
    assert_eq!((tally, reports), (expected, vec![]));

    let (again, _) = run_with(default_import(), &store, lines(all));
    let expected = Tally {
        stored: 0,
        already_stored: 4,
        ..expected
    };
    assert_eq!(again, expected);
}

#[test]
fn 受け付けの制限は_指定したときだけ適用する() {
    let config: Config = toml::from_str(
        "[limits]\nallowed_kinds = [0, 1]\nmax_content_length = 5\ncreated_at_past_secs = 10\nmax_event_tags = 2\n",
    )
    .unwrap();
    let many_tags: &[&[&str]] = &[&["t", "a"], &["t", "b"], &["t", "c"]];
    let events = [
        signed(1, 1, 100, &[], "short"),
        signed(1, 1, 101, &[], "longer"),
        signed(1, 7, 102, &[], ""),
        signed(1, 1, 103, many_tags, ""),
        signed(1, 1, 104, &[&["expiration", "500"]], ""),
    ];
    let count = |limits| {
        let (store, _dir) = new_store();
        let import = Import {
            limits,
            ..default_import()
        };
        let (tally, reports) = run_with(import, &store, lines(&events));
        assert!(reports.is_empty(), "{reports:?}");
        (tally.stored, tally.refused_by_limits, tally.expired)
    };
    assert_eq!(count(Limits::least()), (4, 0, 1));
    assert_eq!(count(Limits::of_relay(&config).unwrap()), (1, 3, 1));
}

#[test]
fn 管理_api_で禁止した内容は_受け付けの制限を適用するときだけ使い_状態のファイルを作らない() {
    let dir = temporary_dir();
    let mut config = Config::default();
    config.nips.nip86 = true;
    config.management.state_file = dir.path().join("management.json");
    let events = [signed(1, 1, 100, &[], ""), signed(2, 1, 101, &[], "")];
    let stored = |limits| {
        let (store, _dir) = new_store();
        let import = Import {
            limits,
            ..default_import()
        };
        run_with(import, &store, lines(&events)).0.stored
    };
    assert_eq!(stored(Limits::of_relay(&config).unwrap()), 2);
    assert!(!config.management.state_file.exists());

    let ban = |state: &mut State| {
        let key = events[0].pubkey.into();
        state.pubkeys.decide(Decision::Ban, key, String::new())
    };
    Moderation::open(&config).unwrap().change(ban).unwrap();
    assert_eq!(stored(Limits::of_relay(&config).unwrap()), 1);
    assert_eq!(stored(Limits::least()), 2);
}

#[test]
fn 行の順序を保って保存する() {
    let events: Vec<Event> = (0..2000).map(|n| signed(n % 7, 1, n, &[], "")).collect();
    let (store, _dir) = new_store();
    let (tally, _) = run_with(default_import(), &store, lines(&events));
    assert_eq!(tally.stored, 2000);
    let snapshot = store.snapshot().unwrap();
    for (serial, event) in (1..).zip(&events) {
        let record = snapshot.record(serial).unwrap().unwrap();
        assert_eq!(*record.id(), event.id, "{serial}");
    }
}

#[test]
fn 空き容量が足りなければ_エラーになる() {
    let content = "x".repeat(30_000);
    let events: Vec<Event> = (0..100).map(|n| signed(1, 1, n, &[], &content)).collect();
    let (store, _dir) = temporary_store(2 * 1024 * 1024);
    let (result, tally, _) = try_run(small_import(), &store, lines(&events));
    assert!(matches!(result, Err(ImportError::Full)), "{result:?}");
    assert!(tally.stored > 10 && tally.stored < 70, "{tally:?}");
    store.verify().unwrap();
}

#[test]
fn 置き換えで空いた領域を再利用して_容量を超える量を取り込める() {
    let content = "x".repeat(30_000);
    let events: Vec<Event> = (0..200).map(|n| signed(1, 0, n, &[], &content)).collect();
    let (store, _dir) = temporary_store(2 * 1024 * 1024);
    let (tally, _) = run_with(small_import(), &store, lines(&events));
    assert_eq!(tally.stored, 200);
    assert_eq!(query(&store, Filter::default()).len(), 1);
}

#[test]
fn 容量が足りなくなったら_削除予定のイベントをすべて消してから_もう一度保存する() {
    let content = "x".repeat(3_000);
    let note = |created_at| signed(1, 1, created_at, &[], &content);
    let (store, _dir) = temporary_store(4 * 1024 * 1024);
    let save_without_cleaning = |event: &Event| {
        let written = store.write_batch([(event, &json(event)[..])], NOW, 1);
        written.unwrap().outcomes[0]
    };
    let mut targets = Vec::new();
    for created_at in 0.. {
        let event = note(created_at);
        match save_without_cleaning(&event) {
            WriteOutcome::Stored => targets.push(hex::encode(&event.id)),
            outcome => {
                assert_eq!(outcome, WriteOutcome::Full);
                break;
            }
        }
    }
    for targets in targets.chunks(10).take(10) {
        let tags: Vec<[&str; 2]> = targets.iter().map(|id| ["e", id.as_str()]).collect();
        let tags: Vec<&[&str]> = tags.iter().map(|tag| &tag[..]).collect();
        let request = signed(1, 5, 5_000, &tags, "");
        assert_eq!(save_without_cleaning(&request), WriteOutcome::Stored);
    }
    let events: Vec<Event> = (5_000..5_060).map(note).collect();
    assert_eq!(save_without_cleaning(&events[0]), WriteOutcome::Full);

    let (tally, _) = run_with(small_import(), &store, lines(&events));
    assert_eq!(tally.stored, 60);
    assert_eq!(store.stats().unwrap().removing, 0);
}

#[test]
fn 入力を読み取れなければ_読み取れた分を保存してからエラーになる() {
    struct Broken;
    impl io::Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("broken"))
        }
    }
    let events: Vec<Event> = (0..600).map(|n| signed(1, 1, n, &[], "")).collect();
    let input = io::Read::chain(Cursor::new(lines(&events)), Broken);
    let (store, _dir) = new_store();
    let mut tally = Tally::default();
    let result = default_import().run(&store, BufReader::new(input), &mut tally, |_, _| {});
    assert!(matches!(result, Err(ImportError::Read(_))), "{result:?}");
    assert_eq!(tally.stored, 512);
}

#[test]
fn 空のデータベースに_ほかのデータベースの検索インデックスが残っていれば拒否する() {
    let (store, _dir) = new_store();
    let folder = temporary_dir();
    let check = |store: &Store| refuse_index_of_another_database(store, folder.path());
    check(&store).unwrap();
    std::fs::write(folder.path().join("settings"), "").unwrap();
    check(&store).unwrap();
    let segment = "00000000000000000001-00000000000000000100.segment";
    std::fs::write(folder.path().join(segment), "").unwrap();
    assert!(matches!(
        check(&store),
        Err(ImportError::SearchIndexOfAnotherDatabase(_))
    ));
    run_with(default_import(), &store, lines([&signed(1, 1, 1, &[], "")]));
    check(&store).unwrap();
    refuse_index_of_another_database(&store, &folder.path().join("missing")).unwrap();
}

const KINDS: [u16; 9] = [0, 1, 1, 5, 5, 7, 62, 10002, 30023];

#[derive(Debug, Clone)]
enum RawTag {
    EventId(Index),
    Address(u64, u16, &'static str),
    Plain(&'static str, &'static str),
    Expiration(u64),
}

type RawEvent = (u64, u16, u64, Vec<RawTag>, String);

fn raw_event() -> impl Strategy<Value = RawEvent> {
    let value = || select(vec!["", "a", "改行\n\"引用\""]);
    let tag = prop_oneof![
        3 => any::<Index>().prop_map(RawTag::EventId),
        2 => (1..4u64, select(vec![0u16, 10002, 30023]), value())
            .prop_map(|(author, kind, d)| RawTag::Address(author, kind, d)),
        4 => (select(vec!["t", "d"]), value()).prop_map(|(name, value)| RawTag::Plain(name, value)),
        1 => (995..1005u64).prop_map(RawTag::Expiration),
    ];
    let content = select(vec!["", "本文\t\u{1}\u{7f}\\"]).prop_map(str::to_owned);
    (
        1..4u64,
        select(KINDS.to_vec()),
        90..110u64,
        vec(tag, 0..4),
        content,
    )
}

fn build(raws: &[RawEvent]) -> Vec<Event> {
    let mut events: Vec<Event> = Vec::new();
    for (author, kind, created_at, raw_tags, content) in raws {
        let tags = raw_tags.iter().filter_map(|tag| match tag {
            RawTag::EventId(_) if events.is_empty() => None,
            RawTag::EventId(target) => {
                Some(vec!["e".to_owned(), hex::encode(&target.get(&events).id)])
            }
            RawTag::Address(author, kind, d) => {
                let author = hex::encode(&SigningKey::from_seed(*author).pubkey());
                Some(vec!["a".to_owned(), format!("{kind}:{author}:{d}")])
            }
            RawTag::Plain(name, value) => Some(vec![(*name).to_owned(), (*value).to_owned()]),
            RawTag::Expiration(_) if *kind == 5 => None,
            RawTag::Expiration(at) => Some(vec!["expiration".to_owned(), at.to_string()]),
        });
        let tags = tags.collect();
        let key = SigningKey::from_seed(*author);
        events.push(key.sign_event(*created_at, *kind, tags, content.clone()));
    }
    events
}

fn filters() -> Vec<Filter> {
    let mut filters = vec![Filter::default()];
    filters.extend(KINDS.map(|kind| Filter {
        kinds: Some(vec![kind]),
        ..Filter::default()
    }));
    filters.extend((1..4).map(|author| Filter {
        authors: Some(vec![SigningKey::from_seed(author).pubkey()]),
        since: Some(95),
        limit: Some(5),
        ..Filter::default()
    }));
    filters
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(100))]

    #[test]
    fn 書き出した内容を新しいデータベースに取り込むと_同じクエリに同じ結果を返す(
        raws in vec(raw_event(), 0..40),
    ) {
        let events = build(&raws);
        let (source, source_dir) = new_store();
        run_with(default_import(), &source, lines(&events));
        let (source, output) = exported(source, source_dir.path());

        let (restored, restored_dir) = new_store();
        let (tally, reports) = run_with(default_import(), &restored, output.clone());
        prop_assert_eq!(reports, vec![]);
        prop_assert_eq!(tally.stored, output.iter().filter(|byte| **byte == b'\n').count() as u64);
        for filter in filters() {
            let answers = [&source, &restored].map(|store| query(store, filter.clone()));
            prop_assert_eq!(&answers[0], &answers[1], "{:?}", filter);
        }

        let (restored, output_again) = exported(restored, restored_dir.path());
        prop_assert_eq!(output, output_again);

        let tallies = [&source, &restored].map(|store| run_with(default_import(), store, lines(&events)).0);
        prop_assert_eq!(tallies[0], tallies[1]);
        let answers = [&source, &restored].map(|store| query(store, Filter::default()));
        prop_assert_eq!(&answers[0], &answers[1]);
    }

    #[test]
    fn 任意のバイト列を取り込んでも_エラーにならず_正しいイベントだけを保存する(
        noise in vec(vec(any::<u8>(), 0..80), 0..20),
        position in any::<Index>(),
    ) {
        let good = signed(1, 1, 1, &[], "");
        let mut all: Vec<Vec<u8>> = noise.into_iter().map(|line| {
            line.into_iter().filter(|byte| *byte != b'\n').collect()
        }).collect();
        all.insert(position.index(all.len() + 1), json(&good));
        let (store, _dir) = new_store();
        let (tally, reports) = run_with(default_import(), &store, all.join(&b'\n'));
        prop_assert_eq!(tally.stored, 1);
        prop_assert_eq!(tally.invalid, reports.len() as u64);
        prop_assert_eq!(query(&store, Filter::default()).len(), 1);
    }
}
