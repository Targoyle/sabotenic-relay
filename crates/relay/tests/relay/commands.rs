use std::io::{ErrorKind, Write};
use std::path::Path;
use std::process::{Command, Output, Stdio};

use sabotenic_proto::Event;
use sabotenic_proto::signing::SigningKey;
use serde_json::json;
use tempfile::TempDir;

use crate::common::{TestRelay, author, hex_id, note, now, temporary_dir};

const SETTINGS: &str = r#"
[server]
listen = "127.0.0.1:0"
workers = 2
[storage]
path = "db"
map_size_mib = 16
write_budget = 128
[limits]
event_rate_per_sec = 0
event_burst = 0
"#;

fn folder_with_settings() -> TempDir {
    let dir = temporary_dir();
    std::fs::write(dir.path().join("relay.toml"), SETTINGS).unwrap();
    dir
}

fn command(folder: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_sabotenic-relay"));
    let (name, options) = args.split_first().unwrap();
    command
        .arg(name)
        .args(["--config", "relay.toml"])
        .args(options)
        .current_dir(folder)
        .stdin(Stdio::null());
    command
}

pub fn run(folder: &Path, args: &[&str]) -> Output {
    command(folder, args).output().unwrap()
}

pub fn run_with_input(folder: &Path, args: &[&str], input: &[u8]) -> Output {
    let mut child = command(folder, args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if let Err(error) = child.stdin.take().unwrap().write_all(input) {
        assert_eq!(error.kind(), ErrorKind::BrokenPipe);
    }
    child.wait_with_output().unwrap()
}

fn closed_pipe() -> Stdio {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    writer.into()
}

#[cfg(target_os = "linux")]
fn full_device() -> Stdio {
    let device = std::fs::File::options().write(true).open("/dev/full");
    device.unwrap().into()
}

pub const UNWRITABLE: &[fn() -> Stdio] = &[
    closed_pipe,
    #[cfg(target_os = "linux")]
    full_device,
];

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn code(output: &Output) -> i32 {
    output.status.code().unwrap()
}

pub fn succeeded(output: Output) -> Output {
    assert_eq!(code(&output), 0, "{output:?}");
    output
}

fn json_lines<'e>(events: impl IntoIterator<Item = &'e Event>) -> Vec<u8> {
    let mut lines = Vec::new();
    for event in events {
        event.write_json(&mut lines);
        lines.push(b'\n');
    }
    lines
}

fn names(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn deletion_of(seed: u64, created_at: u64, target: &Event) -> Event {
    let tags = vec![vec!["e".to_owned(), hex_id(target)]];
    SigningKey::from_seed(seed).sign_event(created_at, 5, tags, "")
}

#[test]
fn 引数と設定の誤りは_終了コード_2_になる() {
    let dir = folder_with_settings();
    for args in [
        &["export", "--unknown"][..],
        &["export", "--output"],
        &["export", "--overwrite"],
        &["export", "--kinds", "x"],
        &["import", "--output", "a"],
        &["check-database", "extra"],
        &["database-stats", "--config", "missing.toml"],
        &["no-such-command"],
    ] {
        let output = run(dir.path(), args);
        assert_eq!(code(&output), 2, "{args:?}: {output:?}");
        assert!(!output.stderr.is_empty(), "{args:?}");
    }
    assert_eq!(names(dir.path()), ["relay.toml"]);
}

#[test]
fn どのコマンドも_使い方を表示できる() {
    let dir = folder_with_settings();
    for name in ["export", "import", "check-database", "database-stats"] {
        let output = succeeded(run(dir.path(), &[name, "--help"]));
        let usage = format!("usage: sabotenic-relay {name} ");
        assert!(text(&output.stdout).starts_with(&usage), "{name}");
    }
}

#[test]
fn データベースが無ければ_読み取りのコマンドは失敗し_何も作らない() {
    let dir = folder_with_settings();
    for args in [
        &["export", "--output", "events.jsonl"][..],
        &["check-database"],
        &["database-stats"],
    ] {
        let output = run(dir.path(), args);
        assert_eq!(code(&output), 1, "{args:?}: {output:?}");
        assert!(text(&output.stderr).contains("there is no database"));
    }
    assert_eq!(names(dir.path()), ["relay.toml"]);
}

#[test]
fn 取り込んだイベントを_ファイルか標準出力に書き出せる() {
    let dir = folder_with_settings();
    let created_at = now();
    let events: Vec<Event> = (1..=5).map(|n| note(n, created_at + n, "x")).collect();
    std::fs::write(dir.path().join("in.jsonl"), json_lines(&events)).unwrap();

    let imported = succeeded(run(dir.path(), &["import", "--input", "in.jsonl"]));
    assert!(text(&imported.stdout).starts_with("stored: 5\n"));

    let standard = succeeded(run(dir.path(), &["export"]));
    assert_eq!(standard.stdout, json_lines(&events));
    assert_eq!(text(&standard.stderr), "exported 5 events\n");

    let to_file = ["export", "--output", "out.jsonl"];
    let read = || std::fs::read(dir.path().join("out.jsonl")).unwrap();
    assert!(succeeded(run(dir.path(), &to_file)).stdout.is_empty());
    assert_eq!(read(), json_lines(&events));

    std::fs::write(dir.path().join("out.jsonl"), "old").unwrap();
    let refused = run(dir.path(), &to_file);
    assert_eq!(code(&refused), 1);
    assert!(text(&refused.stderr).contains("already exists"));
    assert_eq!(read(), b"old");

    let since = (created_at + 4).to_string();
    let first_author = author(&events[3]);
    let narrowed = [
        &to_file[..],
        &["--overwrite", "--since", &since, "--authors", &first_author],
    ]
    .concat();
    succeeded(run(dir.path(), &narrowed));
    assert_eq!(read(), json_lines([&events[3]]));
    assert_eq!(
        names(dir.path()),
        ["db", "in.jsonl", "out.jsonl", "relay.toml"]
    );
}

#[test]
fn リレーの鍵で署名したイベントも_制限を適用するかによらず取り込める() {
    let key = SigningKey::from_bytes([0x0b; 32]).unwrap();
    let group = vec![vec!["d".to_owned(), "a".to_owned()]];
    let events =
        [(39000, group), (1, Vec::new())].map(|(kind, tags)| key.sign_event(now(), kind, tags, ""));
    for options in [&["import"][..], &["import", "--apply-limits"]] {
        let dir = folder_with_settings();
        std::fs::write(dir.path().join("relay.key"), "0b".repeat(32)).unwrap();
        let settings = SETTINGS.replace("[server]", "[server]\nsecret_key_file = \"relay.key\"");
        std::fs::write(dir.path().join("relay.toml"), settings).unwrap();
        std::fs::write(dir.path().join("in.jsonl"), json_lines(&events)).unwrap();
        let imported = succeeded(run(
            dir.path(),
            &[options, &["--input", "in.jsonl"]].concat(),
        ));
        let output = text(&imported.stdout);
        assert!(output.starts_with("stored: 2\n"), "{options:?} {output}");
    }
}

#[test]
fn 不正な行と破損したレコードは_終了コード_3_で報告する() {
    let dir = folder_with_settings();
    let events: Vec<Event> = (1..=3).map(|n| note(n, now(), "x")).collect();
    let input = [b"broken\n".to_vec(), json_lines(&events)].concat();
    let imported = run_with_input(dir.path(), &["import"], &input);
    assert_eq!(code(&imported), 3, "{imported:?}");
    assert!(text(&imported.stderr).starts_with("line 1: "));
    assert!(text(&imported.stdout).ends_with("invalid lines: 1\n"));

    let checked = succeeded(run(dir.path(), &["check-database"]));
    assert_eq!(text(&checked.stdout), "events: 3\nno problem was found\n");

    break_record_header(&dir.path().join("db/data.mdb"), &events[1]);
    let checked = run(dir.path(), &["check-database"]);
    assert_eq!(code(&checked), 3, "{checked:?}");
    assert!(text(&checked.stdout).contains("problem: "));
    let exported = run(dir.path(), &["export"]);
    assert_eq!(code(&exported), 3, "{exported:?}");
    assert_eq!(exported.stdout, json_lines([&events[0], &events[2]]));
    assert!(text(&exported.stderr).contains("left out 1 damaged records"));
}

#[test]
fn 標準出力に書けなければ_終了コード_1_で報告する() {
    let dir = folder_with_settings();
    let lines = json_lines(&[note(1, now(), "x")]);
    std::fs::write(dir.path().join("in.jsonl"), lines).unwrap();
    for unwritable in UNWRITABLE {
        for args in [
            &["import", "--input", "in.jsonl"][..],
            &["check-database"],
            &["database-stats"],
            &["export"],
            &["export", "--help"],
        ] {
            let output = command(dir.path(), args)
                .stdout(unwritable())
                .output()
                .unwrap();
            assert_eq!(code(&output), 1, "{args:?}: {output:?}");
            let reason = text(&output.stderr);
            assert!(reason.starts_with("cannot write the output: "), "{reason}");
        }
    }
    let output = succeeded(run(dir.path(), &["export"]));
    assert_eq!(output.stdout.iter().filter(|&&b| b == b'\n').count(), 1);
}

#[test]
fn 標準エラーに書けなくても_最後まで処理する() {
    for unwritable in UNWRITABLE {
        let dir = folder_with_settings();
        let events = [note(1, now(), "x")];
        let input = [b"broken\n".to_vec(), json_lines(&events)].concat();
        std::fs::write(dir.path().join("in.jsonl"), input).unwrap();
        let without_diagnostics = |args: &[&str]| {
            let mut command = command(dir.path(), args);
            command.stderr(unwritable()).output().unwrap()
        };
        let imported = without_diagnostics(&["import", "--input", "in.jsonl"]);
        assert_eq!(code(&imported), 3, "{imported:?}");
        assert!(text(&imported.stdout).starts_with("stored: 1\n"));
        let exported = succeeded(without_diagnostics(&["export"]));
        assert_eq!(exported.stdout, json_lines(&events));
        assert_eq!(code(&without_diagnostics(&["export", "--unknown"])), 2);
    }
}

#[test]
fn データベースを使わない表示も_書けなければ終了コードで報告する() {
    for unwritable in UNWRITABLE {
        let dir = folder_with_settings();
        let relay = |args: &[&str]| {
            let mut command = Command::new(env!("CARGO_BIN_EXE_sabotenic-relay"));
            command.args(args).current_dir(dir.path());
            command
        };
        for args in [
            &["--version"][..],
            &["--help"],
            &["--config", "relay.toml", "--check-config"],
            &["generate-key", "relay.key"],
        ] {
            let output = relay(args).stdout(unwritable()).output().unwrap();
            assert_eq!(code(&output), 1, "{args:?}: {output:?}");
            let reason = text(&output.stderr);
            assert!(reason.starts_with("cannot write the output: "), "{reason}");
        }
        for (args, expected) in [
            (&["--unknown"][..], 2),
            (&["--config", "missing.toml"], 2),
            (&["generate-key", "relay.key"], 1),
        ] {
            let output = relay(args).stderr(unwritable()).output().unwrap();
            assert_eq!(code(&output), expected, "{args:?}: {output:?}");
        }
    }
}

fn break_record_header(data_file: &Path, event: &Event) {
    const ID_OFFSET: usize = 16;
    let mut data = std::fs::read(data_file).unwrap();
    let id_and_author = [event.id, event.pubkey].concat();
    let found: Vec<usize> = data
        .windows(id_and_author.len())
        .enumerate()
        .filter(|(_, bytes)| *bytes == id_and_author)
        .map(|(at, _)| at - ID_OFFSET)
        .collect();
    assert!(!found.is_empty());
    for start in found {
        data[start] = u8::MAX;
    }
    std::fs::write(data_file, data).unwrap();
}

#[test]
fn 統計は_kind_ごとの件数とファイルのサイズを表示する() {
    let dir = folder_with_settings();
    let first = note(1, now(), "a");
    let events = [
        first.clone(),
        note(1, now(), "b"),
        note(2, now(), "c"),
        deletion_of(1, now(), &first),
    ];
    succeeded(run_with_input(
        dir.path(),
        &["import"],
        &json_lines(&events),
    ));
    let output = succeeded(run(dir.path(), &["database-stats"]));
    let printed = text(&output.stdout);
    let lines: Vec<&str> = printed.lines().collect();
    let file_bytes = std::fs::metadata(dir.path().join("db/data.mdb"))
        .unwrap()
        .len();
    for expected in [
        "events: 3",
        "events waiting for removal: 0",
        "deletion marks: 1",
        "banned public keys whose events are being erased: 0",
        "events of kind 1: 2",
        "events of kind 5: 1",
        "largest file bytes allowed: 16777216",
    ] {
        assert!(lines.contains(&expected), "{expected}: {printed}");
    }
    let value = |name: &str| -> u64 {
        let line = lines.iter().find_map(|line| line.strip_prefix(name));
        line.unwrap().strip_prefix(": ").unwrap().parse().unwrap()
    };
    assert!(value("file bytes") <= file_bytes, "{printed}");
    assert_eq!(
        value("used bytes") + value("unused bytes in the file"),
        value("file bytes")
    );
}

#[test]
fn 書き出したファイルから復元したリレーは_元のリレーと同じ応答を返す() {
    let created_at = now() - 100;
    let deleted = note(1, created_at, "消す");
    let profile = |n: u64, content: &str| {
        SigningKey::from_seed(1).sign_event(created_at + n, 0, vec![], content)
    };
    let events = [
        deleted.clone(),
        note(2, created_at + 1, "残す"),
        profile(1, "old"),
        profile(2, "new"),
        deletion_of(1, created_at + 3, &deleted),
    ];
    let mut original = TestRelay::start(|_| {});
    let mut client = original.connect();
    for event in &events {
        client.publish_accepted(event);
    }
    let answers = client.query("all", json!({}));
    assert_eq!(answers.len(), 3);
    drop(client);
    original.stop();

    let settings = |folder: &Path| format!("[storage]\npath = {:?}\n", folder.join("db"));
    let write_settings = |folder: &Path| {
        std::fs::write(folder.join("relay.toml"), settings(folder)).unwrap();
    };
    write_settings(original.folder());
    let output = succeeded(run(original.folder(), &["export"]));

    let mut restored = TestRelay::start(|_| {});
    restored.stop();
    write_settings(restored.folder());
    succeeded(run_with_input(
        restored.folder(),
        &["import"],
        &output.stdout,
    ));
    restored.restart();
    let mut client = restored.connect();
    assert_eq!(client.query("all", json!({})), answers);
    let (accepted, reason) = client.publish(&deleted);
    assert!(!accepted && reason.starts_with("blocked: "), "{reason}");
}

fn event_counts(folder: &Path) -> Vec<String> {
    let output = succeeded(run(folder, &["database-stats"]));
    let printed = text(&output.stdout);
    let lines = printed.lines();
    let counts = lines.filter(|line| line.starts_with("events: ") || line.contains(" of kind "));
    counts.map(str::to_owned).collect()
}

#[test]
fn 復元の手順どおりに_書き出し_取り込み_検査_件数の比較をすると_元のデータベースと一致する() {
    let created_at = now() - 100;
    let signed = |seed: u64, kind: u16, after: u64, tags: &[&[&str]]| {
        let tags = tags
            .iter()
            .map(|tag| tag.iter().map(|&part| part.to_owned()).collect());
        SigningKey::from_seed(seed).sign_event(created_at + after, kind, tags.collect(), "")
    };
    let deleted = note(1, created_at, "消す");
    let events = [
        deleted.clone(),
        signed(1, 0, 0, &[]),
        signed(1, 0, 1, &[]),
        deletion_of(1, created_at + 2, &deleted),
        note(2, created_at, "消去する"),
        signed(2, 62, 1, &[&["relay", "wss://relay.example"]]),
        note(2, created_at + 2, "依頼より新しい"),
        note(3, created_at, "残す"),
        note(3, created_at + 1, "残す"),
    ];
    let dir = temporary_dir();
    let folder = dir.path();
    let settings = SETTINGS.replace(
        "[storage]",
        "public_url = \"wss://relay.example/\"\n[nips]\nnip62 = true\n[storage]",
    );
    std::fs::write(folder.join("relay.toml"), settings).unwrap();
    std::fs::write(folder.join("received.jsonl"), json_lines(&events)).unwrap();
    succeeded(run(folder, &["import", "--input", "received.jsonl"]));

    succeeded(run(folder, &["export", "--output", "backup.jsonl"]));
    let counts = event_counts(folder);
    assert_eq!(
        counts,
        [
            "events: 6",
            "events of kind 0: 1",
            "events of kind 1: 3",
            "events of kind 5: 1",
            "events of kind 62: 1",
        ]
    );
    std::fs::rename(folder.join("db"), folder.join("db.old")).unwrap();

    let imported = succeeded(run(folder, &["import", "--input", "backup.jsonl"]));
    assert!(text(&imported.stdout).starts_with("stored: 6\n"));
    let checked = succeeded(run(folder, &["check-database"]));
    assert_eq!(text(&checked.stdout), "events: 6\nno problem was found\n");
    assert_eq!(event_counts(folder), counts);
    let exported = succeeded(run(folder, &["export"]));
    let backup = std::fs::read(folder.join("backup.jsonl")).unwrap();
    assert_eq!(text(&exported.stdout), text(&backup));

    let again = succeeded(run(folder, &["import", "--input", "received.jsonl"]));
    let printed = text(&again.stdout);
    for expected in [
        "stored: 0",
        "already stored: 6",
        "older than a stored version: 1",
        "deleted by a deletion request: 1",
        "erased by a request to vanish: 1",
    ] {
        assert!(printed.lines().any(|line| line == expected), "{printed}");
    }
    assert_eq!(event_counts(folder), counts);
}

#[cfg(unix)]
pub mod while_running {
    use std::collections::HashSet;
    use std::io::{BufRead, BufReader};
    use std::net::TcpStream;
    use std::os::unix::process::ExitStatusExt;
    use std::process::{Child, ExitStatus};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use serde_json::Value;

    use super::*;
    use crate::common::{Client, Dialed, PATIENCE, event_message};

    fn ids(lines: &[u8]) -> Vec<String> {
        let id_of = |line: &str| {
            let event: Value = serde_json::from_str(line).unwrap();
            event["id"].as_str().unwrap().to_owned()
        };
        text(lines).lines().map(id_of).collect()
    }

    fn hex_ids(events: &[Event]) -> Vec<String> {
        events.iter().map(hex_id).collect()
    }

    fn terminate(process: &Child) {
        let id = process.id().to_string();
        let sent = Command::new("kill").args(["-TERM", &id]).status().unwrap();
        assert!(sent.success());
    }

    fn ended_in_time(process: &mut Child) -> Option<ExitStatus> {
        let started = Instant::now();
        while started.elapsed() < PATIENCE {
            if let Some(status) = process.try_wait().unwrap() {
                return Some(status);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        process.kill().unwrap();
        process.wait().unwrap();
        None
    }

    pub struct RunningRelay {
        process: Child,
        pub address: String,
    }

    impl RunningRelay {
        pub fn start(folder: &Path) -> Self {
            let mut process = Command::new(env!("CARGO_BIN_EXE_sabotenic-relay"))
                .args(["--config", "relay.toml"])
                .current_dir(folder)
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let mut log = BufReader::new(process.stderr.take().unwrap()).lines();
            let address = log.by_ref().map(Result::unwrap).find_map(|line| {
                let mut words = line.split_whitespace();
                words.find_map(|word| word.strip_prefix("address=").map(str::to_owned))
            });
            std::thread::spawn(move || log.for_each(drop));
            Self {
                process,
                address: address.unwrap(),
            }
        }

        pub fn connect(&self) -> Client {
            let stream = TcpStream::connect(&self.address).unwrap();
            stream.wait_at_most(PATIENCE);
            Client::shake_hands(stream, &[]).unwrap()
        }

        pub fn stop(mut self) {
            terminate(&self.process);
            assert!(self.process.wait().unwrap().success());
        }
    }

    impl Drop for RunningRelay {
        fn drop(&mut self) {
            let _ = self.process.kill();
            let _ = self.process.wait();
        }
    }

    #[test]
    fn リレーが保存を続けている間に書き出しても_応答済みのイベントを漏らさず_リレーも止まらない() {
        const NOTES_BEFORE: u64 = 1500;
        let dir = folder_with_settings();
        let relay = RunningRelay::start(dir.path());
        let created_at = now() - 10_000;
        let mut client = relay.connect();
        let before: Vec<Event> = (0..NOTES_BEFORE)
            .map(|n| note(1, created_at + n, "x".repeat(200)))
            .collect();
        for events in before.chunks(100) {
            for event in events {
                client.send_text(event_message(event));
            }
            for event in events {
                assert_eq!(client.recv(), json!(["OK", hex_id(event), true, ""]));
            }
        }
        let accepted = Mutex::new(hex_ids(&before));
        let mut publish = |event: Event| {
            client.publish_accepted(&event);
            accepted.lock().unwrap().push(hex_id(&event));
        };

        let is_enough = AtomicBool::new(false);
        let last_export = std::thread::scope(|scope| {
            let publisher = scope.spawn(|| {
                let mut published = 0;
                while !is_enough.load(Ordering::Relaxed) {
                    publish(note(2, created_at + published, "y"));
                    published += 1;
                }
                published
            });
            let mut last = Vec::new();
            for round in 0..5 {
                let name = format!("{round}.jsonl");
                let expected: Vec<String> = accepted.lock().unwrap().clone();
                succeeded(run(dir.path(), &["export", "--output", &name]));
                succeeded(run(dir.path(), &["check-database"]));
                last = std::fs::read(dir.path().join(name)).unwrap();
                let found = ids(&last);
                assert_eq!(found[..expected.len()], expected);
                let unique: HashSet<&String> = found.iter().collect();
                assert_eq!(unique.len(), found.len());
            }
            is_enough.store(true, Ordering::Relaxed);
            assert!(publisher.join().unwrap() > 0);
            last
        });

        let accepted = accepted.into_inner().unwrap();
        assert!(ids(&last_export).len() > NOTES_BEFORE as usize);
        relay.stop();
        let output = succeeded(run(dir.path(), &["export"]));
        assert_eq!(ids(&output.stdout), accepted);
    }

    #[test]
    fn リレーの稼働中は取り込みを拒否し_停止した後は取り込める() {
        let dir = folder_with_settings();
        let relay = RunningRelay::start(dir.path());
        let events = [note(1, now(), "x")];
        let input = json_lines(&events);
        let refused = run_with_input(dir.path(), &["import"], &input);
        assert_eq!(code(&refused), 1, "{refused:?}");
        assert!(text(&refused.stderr).contains("stop the relay"));
        assert!(relay.connect().query("all", json!({})).is_empty());
        relay.stop();

        succeeded(run_with_input(dir.path(), &["import"], &input));
        let output = succeeded(run(dir.path(), &["export"]));
        assert_eq!(ids(&output.stdout), hex_ids(&events));
    }

    #[test]
    fn 標準出力の読み手が止まっていても_終了シグナルで書き出しを終了する() {
        const SIGTERM: i32 = 15;
        let dir = folder_with_settings();
        let larger_than_pipe: Vec<Event> = (0..400)
            .map(|n| note(1, now() - n, "x".repeat(1000)))
            .collect();
        let input = json_lines(&larger_than_pipe);
        succeeded(run_with_input(dir.path(), &["import"], &input));
        let mut export = command(dir.path(), &["export"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut stalled = BufReader::new(export.stdout.take().unwrap());
        stalled.read_line(&mut String::new()).unwrap();
        terminate(&export);
        let status = ended_in_time(&mut export);
        assert_eq!(status.and_then(|status| status.signal()), Some(SIGTERM));
    }

    #[test]
    fn 取り込みの途中は_リレーを起動できない() {
        let dir = folder_with_settings();
        let mut import = command(dir.path(), &["import"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = import.stdin.take().unwrap();
        input.write_all("x\n".repeat(1000).as_bytes()).unwrap();
        let mut log = BufReader::new(import.stderr.take().unwrap()).lines();
        assert!(log.next().unwrap().unwrap().starts_with("line 1: "));

        let refused = Command::new(env!("CARGO_BIN_EXE_sabotenic-relay"))
            .args(["--config", "relay.toml"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert_eq!(code(&refused), 1, "{refused:?}");
        assert!(text(&refused.stderr).contains("another process has the database open"));

        drop(input);
        assert_eq!(log.count(), 999);
        assert_eq!(import.wait().unwrap().code(), Some(3));
        let relay = RunningRelay::start(dir.path());
        assert!(relay.connect().query("all", json!({})).is_empty());
    }
}
