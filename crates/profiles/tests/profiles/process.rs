use std::fs;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixDatagram;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use tempfile::{TempDir, tempdir};

use crate::common::{
    FakeRelay, FakeSource, PATIENCE, Running, next, ok, profile, pubkeys, run_to_end, settings,
    sorted,
};

const QUICK: &str = "[limits]\nmin_interval_ms = 100\nretry_failed_secs = 1\n";
const REPORT: &str = "asked the sources for profiles";

fn relay_in(dir: &TempDir) -> FakeRelay {
    FakeRelay::storing_everything(&dir.path().join("relay.sock"))
}

#[test]
fn 通知をまとめて問い合わせ_見つかったプロフィールをリレーに送り_件数だけを記録する() {
    let dir = tempdir().unwrap();
    let relay = relay_in(&dir);
    let source = FakeSource::answering((1..=3).map(|seed| profile(seed, 10, "{}")).collect());
    let extra =
        "[limits]\nbatch_wait_ms = 1000\nmin_interval_ms = 100\nmax_authors_per_request = 4\n";
    let mut running = Running::start(&dir, &[&source], extra);
    running.notify(&pubkeys([1, 2]));
    running.notify(&pubkeys([2, 3]));
    running.notify(&pubkeys([4]));
    assert_eq!(next(&source.requests), sorted(pubkeys([1, 2, 3, 4])));
    for _ in 0..3 {
        next(&relay.published)
            .event
            .verify(&mut Vec::new())
            .unwrap();
    }
    let report = running.wait_for_line(REPORT);
    for count in ["authors=4", "found=3", "missing=1", "failed=0", "stored=3"] {
        assert!(report.contains(count), "{report}");
    }

    running.notify(&pubkeys([1, 2, 3, 4, 5]));
    assert_eq!(next(&source.requests), pubkeys([5]));
    running.wait_for_line(REPORT);
    running.ask_to_stop("-TERM");
    let (status, rest) = running.wait();
    assert_eq!(status.code(), Some(0));
    assert_eq!(rest.len(), 1, "{rest:#?}");
    assert!(rest[0].ends_with("stopped"), "{rest:#?}");
}

#[test]
fn 不正な長さの通知と無効な公開鍵を捨てて_動き続ける() {
    let dir = tempdir().unwrap();
    let _relay = relay_in(&dir);
    let source = FakeSource::answering(vec![]);
    let extra = format!("{QUICK}[log]\nlevel = \"debug\"\n");
    let mut running = Running::start(&dir, &[&source], &extra);
    let valid = pubkeys([1])[0];
    for length in [0, 1, 31, 33, 3199, 3201, 3232, 10_000] {
        let notice: Vec<u8> = valid.into_iter().cycle().take(length).collect();
        running.notify_bytes(&notice);
        running.wait_for_line("ignored a notice");
    }
    running.notify(&[[0; 32], valid, [0xff; 32]]);
    assert_eq!(next(&source.requests), [valid]);
}

#[test]
fn 上限の_100_個の公開鍵を_1_つの通知で受け取る() {
    let dir = tempdir().unwrap();
    let _relay = relay_in(&dir);
    let source = FakeSource::answering(vec![]);
    let extra = "[limits]\nmax_authors_per_request = 100\n";
    let running = Running::start(&dir, &[&source], extra);
    running.notify(&pubkeys(0..100));
    assert_eq!(next(&source.requests), sorted(pubkeys(0..100)));
}

#[test]
fn リレーが停止していても動き続け_再起動の後は保存できる() {
    let dir = tempdir().unwrap();
    let source = FakeSource::answering((1..=2).map(|seed| profile(seed, 10, "{}")).collect());
    let mut running = Running::start(&dir, &[&source], QUICK);
    running.notify(&pubkeys([1]));
    let report = running.wait_for_line(REPORT);
    assert!(report.contains("failed=1") && report.contains("undelivered=1"));

    let relay = relay_in(&dir);
    let started = Instant::now();
    let published = loop {
        running.notify(&pubkeys([1]));
        let waited = Duration::from_millis(100);
        if let Ok(published) = relay.published.recv_timeout(waited) {
            break published;
        }
        assert!(started.elapsed() < PATIENCE);
    };
    assert_eq!(published.event, profile(1, 10, "{}"));
    drop(relay);

    let relay = relay_in(&dir);
    running.notify(&pubkeys([2]));
    assert_eq!(next(&relay.published).event, profile(2, 10, "{}"));
}

#[test]
fn 待機中でも問い合わせの途中でも_シグナルを受けたらソケットを消して終了する() {
    let dir = tempdir().unwrap();
    let (sender, connected) = mpsc::channel();
    let silent = FakeSource::raw(move |mut stream| {
        let _ = sender.send(());
        let _ = stream.read_to_end(&mut Vec::new());
    });
    let socket = dir.path().join("wanted.sock");
    for signal in ["-TERM", "-INT"] {
        for is_asking in [false, true] {
            let extra = "[limits]\nrequest_timeout_secs = 60\nbatch_wait_ms = 0\n";
            let mut running = Running::start(&dir, &[&silent], extra);
            assert!(socket.exists());
            if is_asking {
                running.notify(&pubkeys([1]));
                next(&connected);
            }
            running.ask_to_stop(signal);
            let (status, rest) = running.wait();
            assert_eq!(status.code(), Some(0), "{signal} {is_asking}");
            assert!(rest.last().unwrap().ends_with("stopped"), "{rest:#?}");
            assert!(!socket.exists());
        }
    }
}

#[test]
fn 異常終了で残ったソケットは作り直し_アクセス権を設定どおりにする() {
    let dir = tempdir().unwrap();
    let source = FakeSource::answering(vec![]);
    let socket = dir.path().join("wanted.sock");
    drop(UnixDatagram::bind(&socket).unwrap());
    assert!(socket.exists());
    let running = Running::start(&dir, &[&source], "");
    let mode = fs::metadata(&socket).unwrap().permissions().mode();
    assert_eq!(mode & 0o7777, 0o660);
    running.notify(&pubkeys([1]));
    assert_eq!(next(&source.requests), pubkeys([1]));
}

#[test]
fn ソケット以外のファイルがあるか_別のプロセスが使っていれば起動しない() {
    let dir = tempdir().unwrap();
    let source = FakeSource::answering(vec![]);
    let socket = dir.path().join("wanted.sock");
    fs::write(&socket, "大事な中身").unwrap();
    let mut refused = Running::start_without_waiting(&dir, &[&source], "");
    let (status, log) = refused.wait();
    assert_eq!(status.code(), Some(1));
    assert!(log.last().unwrap().contains("is not a socket"), "{log:#?}");
    assert_eq!(fs::read_to_string(&socket).unwrap(), "大事な中身");
    fs::remove_file(&socket).unwrap();

    let first = Running::start(&dir, &[&source], "");
    let mut second = Running::start_without_waiting(&dir, &[&source], "");
    let (status, log) = second.wait();
    assert_eq!(status.code(), Some(1));
    let reason = "another process is using the socket";
    assert!(log.last().unwrap().contains(reason), "{log:#?}");
    first.notify(&pubkeys([1]));
    assert_eq!(next(&source.requests), pubkeys([1]));
}

#[test]
fn 信頼する証明書が_1_つも無ければ起動しない() {
    let dir = tempdir().unwrap();
    let source = FakeSource::answering(vec![]);
    fs::write(dir.path().join("authority.pem"), "").unwrap();
    let text = settings(dir.path(), &[&source], "");
    fs::write(dir.path().join("profiles.toml"), text).unwrap();
    let (code, _, err) = run_to_end(&dir, &["--config", "profiles.toml"]);
    assert_eq!(code, Some(1));
    assert!(err.contains("cannot find any trusted certificate"), "{err}");
    assert!(!dir.path().join("wanted.sock").exists());
}

#[test]
fn 設定を検査し_誤りは英語で示して終了する() {
    let dir = tempdir().unwrap();
    let source = FakeSource::answering(vec![]);
    let write = |text: &str| fs::write(dir.path().join("profiles.toml"), text).unwrap();
    let check = ["--config", "profiles.toml", "--check-config"];

    write(&settings(dir.path(), &[&source], ""));
    let (code, out, err) = run_to_end(&dir, &check);
    assert_eq!((code, err.as_str()), (Some(0), ""));
    assert!(out.starts_with("configuration is valid"), "{out}");
    assert!(!dir.path().join("wanted.sock").exists());

    for (text, reason) in [
        ("", "at least one [[sources]]"),
        ("[limits]\nx = 1\n", "unknown field"),
        ("[[sources]]\nurl = \"ws://127.0.0.1:1/\"\n", "wss://"),
        ("[", "invalid configuration format"),
    ] {
        write(text);
        for args in [&check[..], &check[..2]] {
            let (code, out, err) = run_to_end(&dir, args);
            assert_eq!((code, out.as_str()), (Some(2), ""), "{text}");
            assert!(err.contains(reason) && err.is_ascii(), "{err}");
        }
    }
    let (code, _, err) = run_to_end(&dir, &["--config", "missing.toml"]);
    assert_eq!(code, Some(2));
    assert!(err.contains("missing.toml"), "{err}");
}

#[test]
fn 引数の誤りは使い方を示し_バージョンとヘルプは標準出力に出す() {
    let dir = tempdir().unwrap();
    for args in [
        &[][..],
        &["--config"],
        &["--check-config"],
        &["profiles.toml"],
        &["--unknown"],
    ] {
        let (code, out, err) = run_to_end(&dir, args);
        assert_eq!((code, out.as_str()), (Some(2), ""), "{args:?}");
        assert!(err.contains("usage: sabotenic-profiles"), "{err}");
    }
    let (code, out, _) = run_to_end(&dir, &["--version"]);
    assert_eq!(code, Some(0));
    assert!(out.starts_with("sabotenic-profiles 0."), "{out}");
    let (code, out, _) = run_to_end(&dir, &["--help"]);
    assert_eq!(code, Some(0));
    assert!(out.contains("--check-config"), "{out}");
}

#[test]
fn リレーが拒否した理由は_詳細なログにだけ_エスケープして記録する() {
    let refuse = |event: &sabotenic_proto::Event| vec![ok(event, false, r"blocked: \u001b[31mx")];
    for (level, is_shown) in [("info", false), ("debug", true)] {
        let dir = tempdir().unwrap();
        let _relay = FakeRelay::start(&dir.path().join("relay.sock"), refuse);
        let source = FakeSource::answering(vec![profile(1, 10, "{}")]);
        let extra = format!("[log]\nlevel = \"{level}\"\n");
        let mut running = Running::start(&dir, &[&source], &extra);
        running.notify(&pubkeys([1]));
        if is_shown {
            let line = running.wait_for_line("the relay refused a profile");
            assert!(line.contains(r"blocked: \u{1b}[31mx"), "{line}");
            running.wait_for_line(REPORT);
        } else {
            let line = running.next_line();
            assert!(
                line.contains(REPORT) && line.contains("refused=1"),
                "{line}"
            );
        }
    }
}
