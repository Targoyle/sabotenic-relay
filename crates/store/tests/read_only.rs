mod common;

use std::collections::BTreeMap;
use std::fs::File;
use std::path::Path;

use common::*;
use sabotenic_proto::{EventView, Filter};
use sabotenic_store::{Export, Progress, ReadOnlyStore, Store, StoreError, StoreOptions};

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
fn ほかのプロセスが書き込み用に開いていれば_書き込み用には開けない() {
    let dir = close(TestStore::new());
    let lock = File::open(dir.path().join("writer.lock")).unwrap();
    lock.lock().unwrap();
    let opened = Store::open(dir.path(), &options());
    assert!(matches!(opened, Err(StoreError::InUse)));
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
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};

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

    fn hold_snapshot(dir: &Path) -> Child {
        let mut holder = Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "--nocapture", HOLDER])
            .env(HELD_FOLDER, dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let output = BufReader::new(holder.stdout.take().unwrap());
        let mut lines = output.lines().map(Result::unwrap);
        assert!(lines.any(|line| line == HOLDING));
        holder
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
