mod common;

use std::collections::BTreeMap;
use std::fs::File;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

use common::*;
use sabotenic_proto::{EventView, Filter};
use sabotenic_store::{Export, Progress, ReadOnlyStore, Store, StoreError, StoreOptions};

static STARTING_A_PROCESS: Mutex<()> = Mutex::new(());

fn keep_processes_from_starting() -> MutexGuard<'static, ()> {
    STARTING_A_PROCESS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

fn open_read_only(dir: &Path) -> Result<ReadOnlyStore, StoreError> {
    ReadOnlyStore::open(dir, &options())
}

fn file_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn close(t: TestStore) -> tempfile::TempDir {
    let TestStore { store, dir } = t;
    drop(store);
    dir
}

#[test]
fn データベースが無ければ_エラーを返して何も作らない() {
    let dir = temp_dir();
    let missing = dir.path().join("db");
    assert!(matches!(
        open_read_only(&missing),
        Err(StoreError::NotFound)
    ));
    assert!(matches!(
        open_read_only(dir.path()),
        Err(StoreError::NotFound)
    ));
    assert!(file_names(dir.path()).is_empty());
}

#[test]
fn 書き込めないデータファイルでも開けて_全機能を使っても内容を変えない() {
    let t = TestStore::new();
    let events: Vec<_> = (1..=50)
        .map(|n| event(n, n % 3, 1, u64::from(n), &[&["t", "x"]]))
        .collect();
    t.write_many(&events);
    t.write(&request_for(60, 1, &events[..5]));
    let map_size = t.store.stats().unwrap().map_size;
    let dir = close(t);
    let data_file = dir.path().join("data.mdb");
    let read = || std::fs::read(&data_file).unwrap();
    let before = read();
    let writable = std::fs::metadata(&data_file).unwrap().permissions();
    let mut not_writable = writable.clone();
    not_writable.set_readonly(true);
    std::fs::set_permissions(&data_file, not_writable).unwrap();

    for other_map_size in [MAP_SIZE / 4, MAP_SIZE * 4] {
        let options = StoreOptions {
            map_size: other_map_size,
            ..options()
        };
        let store = ReadOnlyStore::open(dir.path(), &options).unwrap();
        assert_eq!(store.stats().unwrap().map_size, map_size);
        store.verify().unwrap();
        store.kind_counts().unwrap();
        let mut ids = Vec::new();
        let mut export = Export::new(Filter::default());
        let sink = |record: &sabotenic_store::Record<'_>| ids.push(record.id()[0]);
        let progress = store.export_step(&mut export, NOW, usize::MAX, sink);
        assert_eq!(progress.unwrap(), Progress::Done);
        let snapshot = store.snapshot().unwrap();
        assert_eq!(snapshot.next_serial().unwrap(), 52);
        assert!(ids.contains(&60) && !ids.contains(&1));
    }
    assert!(read() == before, "データファイルの内容が変わった");
    std::fs::set_permissions(&data_file, writable).unwrap();
}

#[test]
fn スキーマバージョンが違うデータベースと_表が足りないデータベースは開けない() {
    let dir = close(TestStore::new());
    put_raw(dir.path(), "meta", b"schema", &999u32.to_be_bytes());
    let error = open_read_only(dir.path()).unwrap_err();
    assert!(
        matches!(error, StoreError::SchemaVersion { found: 999, .. }),
        "{error}"
    );

    let dir = temp_dir();
    put_raw(dir.path(), "meta", b"schema", &2u32.to_be_bytes());
    let error = open_read_only(dir.path()).unwrap_err();
    assert!(
        matches!(error, StoreError::MissingTable("events")),
        "{error}"
    );
}

#[test]
fn 消去用の表が無い古いデータベースを_表が空のものとして読める() {
    let t = TestStore::new();
    let events = [
        event(1, 1, 1, 100, &[]),
        event(2, 2, 62, 200, &[&["relay", "ALL_RELAYS"]]),
        event(3, 2, 1, 100, &[]),
    ];
    t.write_many(&events);
    let old = temp_dir();
    copy_without_vanish_databases(close(t).path(), old.path());
    let read = || std::fs::read(old.path().join("data.mdb")).unwrap();
    let before = read();

    let store = open_read_only(old.path()).unwrap();
    store.verify().unwrap();
    assert_eq!(ids_in(&store), [1, 2, 3]);
    assert_eq!(
        store.kind_counts().unwrap(),
        BTreeMap::from([(1, 2), (62, 1)])
    );
    let stats = store.stats().unwrap();
    let counts = (
        stats.events,
        stats.vanish_marks,
        stats.vanishing,
        stats.vanished_wraps,
        stats.erasing_banned,
    );
    assert_eq!(counts, (3, 0, 0, 0, 0));
    let absent = stats
        .databases
        .iter()
        .filter(|db| db.name.starts_with("vanish"));
    assert!(absent.clone().all(|db| (db.entries, db.bytes) == (0, 0)));
    assert_eq!(absent.count(), 3);
    drop(store);
    assert!(read() == before, "データファイルの内容が変わった");
}

fn ids_in(store: &ReadOnlyStore) -> Vec<u8> {
    let mut ids = Vec::new();
    let mut export = Export::new(Filter::default());
    let sink = |record: &sabotenic_store::Record<'_>| ids.push(record.id()[0]);
    let progress = store.export_step(&mut export, NOW, usize::MAX, sink);
    assert_eq!(progress.unwrap(), Progress::Done);
    ids
}

fn events_to_erase() -> Vec<sabotenic_proto::Event> {
    let mut events: Vec<_> = (1..=30).map(|n| event(n, 1, 1, 100, &[])).collect();
    events.push(event(31, 2, 1059, 100, &[&["p", &hex(&[1; 32])]]));
    events.push(event(32, 1, 1, 201, &[]));
    events.push(event(33, 2, 1, 100, &[]));
    events
}

fn begin_erasing(t: &TestStore) {
    let request = event(40, 1, 62, 200, &[&["relay", "ALL_RELAYS"]]);
    assert_eq!(
        t.vanish(&request, 1).0,
        sabotenic_store::WriteOutcome::Stored
    );
    let stats = t.store.stats().unwrap();
    assert_eq!(stats.vanishing, 1);
    assert!(stats.events > 30, "{stats:?}");
}

#[test]
fn 消去の途中のイベントは_書き出しにも件数にも含めない() {
    let t = TestStore::new();
    t.write_many(&events_to_erase());
    begin_erasing(&t);
    let expected = BTreeMap::from([(1, 2), (62, 1)]);
    assert_eq!(t.store.kind_counts().unwrap(), expected);
    let store = open_read_only(close(t).path()).unwrap();
    assert_eq!(ids_in(&store), [32, 33, 40]);
    assert_eq!(store.kind_counts().unwrap(), expected);
    assert!(!store.snapshot().unwrap().contains(1).unwrap());
    store.verify().unwrap();
}

#[test]
fn 禁止による消去の途中のイベントも_書き出しと件数に含めない() {
    let t = TestStore::new();
    t.write_many(&events_to_erase());
    t.store.erase_author(&[1; 32], &[id(30)]).unwrap();
    assert!(t.store.clean_up(NOW, 1).unwrap().has_backlog);
    let stats = t.store.stats().unwrap();
    assert_eq!(stats.erasing_banned, 1);
    assert!(stats.events > 30, "{stats:?}");
    let expected = BTreeMap::from([(1, 2), (1059, 1)]);
    assert_eq!(t.store.kind_counts().unwrap(), expected);
    let store = open_read_only(close(t).path()).unwrap();
    assert_eq!(ids_in(&store), [30, 31, 33]);
    assert_eq!(store.kind_counts().unwrap(), expected);
    assert!(!store.snapshot().unwrap().contains(1).unwrap());
    store.verify().unwrap();
}

#[test]
fn ほかのプロセスが書き込み用に開いていれば_書き込み用には開けない() {
    let dir = close(TestStore::new());
    let lock = File::open(dir.path().join("writer.lock")).unwrap();
    lock.lock().unwrap();
    let opened = Store::open(dir.path(), &options());
    assert!(matches!(opened, Err(StoreError::InUse)));
    let _no_inherited_lock = keep_processes_from_starting();
    drop(lock);
    Store::open(dir.path(), &options()).unwrap();
}

#[test]
fn すべての複製を破棄するまで_書き込みのロックを保持する() {
    let t = TestStore::new();
    let copy = t.store.clone();
    let dir = close(t);
    let lock = File::open(dir.path().join("writer.lock")).unwrap();
    assert!(lock.try_lock().is_err());
    let _no_inherited_lock = keep_processes_from_starting();
    drop(copy);
    lock.try_lock().unwrap();
}

#[test]
fn kind_ごとの件数は_削除予定のイベントを数えない() {
    let t = TestStore::new();
    assert_eq!(t.store.kind_counts().unwrap(), BTreeMap::new());
    let notes: Vec<_> = (1..=4).map(|n| event(n, 1, 1, 1, &[])).collect();
    t.write_many(&notes);
    t.write_many(&[
        event(5, 1, 0, 1, &[]),
        event(6, 2, 0, 1, &[]),
        event(7, 2, 0, 2, &[]),
        event(8, 1, 65535, 1, &[]),
    ]);
    write_in_steps(&t.store, &[request_for(9, 1, &notes[..3])], NOW, 1);
    let expected = BTreeMap::from([(0, 2), (1, 1), (5, 1), (65535, 1)]);
    assert!(t.store.stats().unwrap().removing > 0);
    assert_eq!(t.store.kind_counts().unwrap(), expected);
    t.clean_all(NOW);
    assert_eq!(t.store.kind_counts().unwrap(), expected);
    let store = open_read_only(close(t).path()).unwrap();
    assert_eq!(store.kind_counts().unwrap(), expected);
}

#[cfg(unix)]
mod with_another_process {
    use std::io::{BufRead, BufReader, Lines, Write};
    use std::process::{Child, ChildStdout, Command, Stdio};

    use super::*;

    const HELD_FOLDER: &str = "SABOTENIC_STORE_TEST_HELD_FOLDER";
    const HOLDING: &str = "holding a snapshot";
    const HOLDER: &str =
        "with_another_process::ほかのテストが起動する_スナップショットを保持し続けるプロセス";

    #[test]
    #[ignore = "ほかのテストが子プロセスとして実行する"]
    fn ほかのテストが起動する_スナップショットを保持し続けるプロセス() {
        let Some(dir) = std::env::var_os(HELD_FOLDER) else {
            return;
        };
        let store = open_read_only(Path::new(&dir)).unwrap();
        let snapshot = store.snapshot().unwrap();
        println!("\n{HOLDING}");
        std::io::stdin().read_line(&mut String::new()).unwrap();
        drop(snapshot);
    }

    const FOUND: &str = "found ";
    const READER: &str =
        "with_another_process::ほかのテストが起動する_開いたまま_要求されるたびに読むプロセス";

    #[test]
    #[ignore = "ほかのテストが子プロセスとして実行する"]
    fn ほかのテストが起動する_開いたまま_要求されるたびに読むプロセス() {
        let Some(dir) = std::env::var_os(HELD_FOLDER) else {
            return;
        };
        let store = open_read_only(Path::new(&dir)).unwrap();
        println!();
        for line in std::io::stdin().lines() {
            line.unwrap();
            println!(
                "{FOUND}{}",
                describe(&ids_in(&store), &store.kind_counts().unwrap())
            );
        }
    }

    fn describe(ids: &[u8], kinds: &BTreeMap<u16, u64>) -> String {
        format!("{ids:?} {kinds:?}")
    }

    fn start(test: &str, dir: &Path) -> (Child, Lines<BufReader<ChildStdout>>) {
        let _starting = keep_processes_from_starting();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "--nocapture", test])
            .env(HELD_FOLDER, dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        (child, output.lines())
    }

    fn hold_snapshot(dir: &Path) -> Child {
        let (holder, lines) = start(HOLDER, dir);
        assert!(lines.map(Result::unwrap).any(|line| line == HOLDING));
        holder
    }

    #[test]
    fn 開いた後に別のプロセスが始めた消去の対象も_読み出さない() {
        let t = TestStore::new();
        t.write_many(&events_to_erase());
        let (mut reader, lines) = start(READER, t.dir.path());
        let mut requests = reader.stdin.take().unwrap();
        let mut found =
            lines.filter_map(|line| Some(line.unwrap().strip_prefix(FOUND)?.to_owned()));
        let mut read = || {
            writeln!(requests).unwrap();
            found.next().unwrap()
        };
        let all: Vec<u8> = (1..=33).collect();
        let kinds = BTreeMap::from([(1, 32), (1059, 1)]);
        assert_eq!(read(), describe(&all, &kinds));
        begin_erasing(&t);
        let kinds = BTreeMap::from([(1, 2), (62, 1)]);
        assert_eq!(read(), describe(&[32, 33, 40], &kinds));
        t.clean_all(NOW);
        assert_eq!(read(), describe(&[32, 33, 40], &kinds));
        drop(requests);
        assert!(reader.wait().unwrap().success());
    }

    #[test]
    fn 読み取り中のプロセスが強制終了しても_クリーンアップの後は解放したページを再利用する() {
        const ROUNDS: u64 = 20;
        const JSON_LEN: usize = 100 * 1024;
        let t = TestStore::new();
        let mut created_at = 0;
        let mut growth = |rounds: u64| {
            let file_bytes = || t.store.stats().unwrap().file_bytes;
            let before = file_bytes();
            for _ in 0..rounds {
                created_at += 1;
                let mut ev = event(1, 1, 10002, created_at, &[]);
                ev.id[..8].copy_from_slice(&created_at.to_be_bytes());
                assert!(
                    write_one(&t.store, &ev, &vec![b'x'; JSON_LEN])
                        .unwrap()
                        .is_stored()
                );
                t.clean_all(NOW);
            }
            file_bytes() - before
        };
        growth(5);
        assert_eq!(growth(ROUNDS), 0);

        let mut holder = hold_snapshot(t.dir.path());
        let while_held = growth(ROUNDS);
        assert!(while_held > ROUNDS * JSON_LEN as u64 / 2, "{while_held}");

        holder.kill().unwrap();
        holder.wait().unwrap();
        growth(5);
        assert_eq!(growth(ROUNDS), 0);
    }
}
