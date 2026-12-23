use std::fs::File;
use std::io::{self, ErrorKind, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use super::day_files::{DayFile, DayFiles};
use super::omission::{LineLimiter, Omission};
use super::utc::Day;
use super::{Line, limit_noted_at_end, lines_lost_with};
use crate::admission::SourceKey;
use crate::clock::Clock;
use crate::repeated::RepeatedReports;

const WRITE_EVERY: Duration = Duration::from_secs(1);
const WRITE_AT_BYTES: usize = 64 * 1024;
const MAX_UNWRITTEN_BYTES: usize = 1024 * 1024;
const CHECK_DATE_EVERY: Duration = Duration::from_secs(60);
const MIB: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Trouble {
    LinesLost,
    FileFull,
    CannotWrite,
    CannotSync,
    CannotRemove,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct SizeLimit {
    mib: u64,
}

impl SizeLimit {
    pub(super) fn of_mib(mib: u64) -> Self {
        Self { mib }
    }

    fn is_unlimited(self) -> bool {
        self.mib == 0
    }

    fn allows(self, bytes: u64) -> bool {
        self.is_unlimited() || bytes <= self.mib.saturating_mul(MIB)
    }

    fn was_reached_at(self, noted_mib: u64) -> bool {
        !self.is_unlimited() && noted_mib >= self.mib
    }
}

#[derive(Debug)]
struct Today {
    file: File,
    len: u64,
    is_full: bool,
}

#[derive(Debug)]
pub struct Recorder {
    lines: Receiver<Line>,
    lost: Arc<AtomicU64>,
    limiter: LineLimiter,
    clock: Clock,
    files: DayFiles,
    limit: SizeLimit,
    day: Day,
    file: Option<Today>,
    unwritten: Vec<u8>,
    write_at: Option<Instant>,
    is_failing: bool,
    reports: RepeatedReports<Trouble>,
}

impl Recorder {
    pub(super) fn new(
        lines: Receiver<Line>,
        lost: Arc<AtomicU64>,
        limiter: LineLimiter,
        clock: Clock,
        files: DayFiles,
        limit: SizeLimit,
    ) -> io::Result<Self> {
        let mut recorder = Self {
            lines,
            lost,
            limiter,
            day: Day::of(clock.unix_millis()),
            clock,
            files,
            limit,
            file: None,
            unwritten: Vec::new(),
            write_at: None,
            is_failing: false,
            reports: RepeatedReports::default(),
        };
        recorder.open_file()?;
        recorder.remove_older_files();
        Ok(recorder)
    }

    #[cfg(test)]
    pub(super) fn queued_lines(&self) -> usize {
        self.lines.try_iter().count()
    }

    pub fn run(mut self) {
        loop {
            let wait = self.write_at.map_or(CHECK_DATE_EVERY, |at| {
                at.saturating_duration_since(Instant::now())
            });
            match self.lines.recv_timeout(wait) {
                Ok(line) => self.take(&line),
                Err(RecvTimeoutError::Timeout) => self.follow_the_clock(),
                Err(RecvTimeoutError::Disconnected) => break,
            }
            if self.is_time_to_write(Instant::now()) {
                self.write_out();
            }
        }
        self.finish();
    }

    fn is_time_to_write(&self, now: Instant) -> bool {
        let is_enough = self.unwritten.len() >= WRITE_AT_BYTES && !self.is_failing;
        is_enough || self.write_at.is_some_and(|at| now >= at)
    }

    fn follow_the_clock(&mut self) {
        let today = Day::of(self.clock.unix_millis());
        if today != self.day {
            self.move_to(today);
        }
    }

    fn take(&mut self, line: &Line) {
        if !self.accept(line) {
            self.lost.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn accept(&mut self, line: &Line) -> bool {
        if line.day != self.day {
            self.move_to(line.day);
        }
        self.keep_to_write(&line.json)
    }

    fn keep_to_write(&mut self, json: &[u8]) -> bool {
        if self.unwritten.len() >= MAX_UNWRITTEN_BYTES {
            return false;
        }
        let added = self.unwritten.len().saturating_add(json.len());
        if let Some(today) = &mut self.file {
            if today.is_full {
                return false;
            }
            if !self.limit.allows(today.len.saturating_add(as_u64(added))) {
                today.is_full = true;
                self.note_full_file();
                return false;
            }
        }
        self.unwritten.extend_from_slice(json);
        self.write_soon();
        true
    }

    fn note_full_file(&mut self) {
        if let Some(line) = Line::of_full_file(self.clock.unix_millis(), self.limit.mib) {
            self.unwritten.extend_from_slice(&line.json);
            self.write_soon();
        }
        self.report_full_file();
    }

    fn is_full(&self) -> bool {
        self.file.as_ref().is_some_and(|today| today.is_full)
    }

    fn write_soon(&mut self) {
        self.write_at
            .get_or_insert_with(|| Instant::now() + WRITE_EVERY);
    }

    fn move_to(&mut self, day: Day) {
        if let Err(error) = self.write_unwritten() {
            self.report_failed_write(&error);
            self.give_up_unwritten();
        }
        self.sync();
        self.day = day;
        if let Err(error) = self.open_file() {
            self.report_failed_write(&error);
        }
        self.remove_older_files();
        if self.lost.load(Ordering::Relaxed) > 0 || self.limiter.has_omissions() {
            self.write_soon();
        }
    }

    fn open_file(&mut self) -> io::Result<()> {
        self.file = None;
        let DayFile { file, len, end } = self.files.open(self.day)?;
        let is_full =
            limit_noted_at_end(&end).is_some_and(|noted| self.limit.was_reached_at(noted));
        self.file = Some(Today { file, len, is_full });
        if is_full {
            self.report_full_file();
        }
        Ok(())
    }

    fn write_out(&mut self) {
        match self.write_unwritten() {
            Ok(()) => {
                self.is_failing = false;
                self.write_at = None;
                self.note_lost_lines();
                self.note_omitted_lines();
            }
            Err(error) => {
                self.is_failing = true;
                self.write_at = Some(Instant::now() + WRITE_EVERY);
                self.report_failed_write(&error);
            }
        }
    }

    fn write_unwritten(&mut self) -> io::Result<()> {
        if self.unwritten.is_empty() {
            return Ok(());
        }
        if self.file.is_none() {
            self.open_file()?;
            self.fit_unwritten_to_file();
        }
        let Some(today) = &mut self.file else {
            return Ok(());
        };
        let (written, result) = write_as_much_as_possible(&mut today.file, &self.unwritten);
        today.len = today.len.saturating_add(as_u64(written));
        self.unwritten.drain(..written.min(self.unwritten.len()));
        result
    }

    fn fit_unwritten_to_file(&mut self) {
        for line in lines_of(&std::mem::take(&mut self.unwritten)) {
            if !self.keep_to_write(line) {
                self.lost
                    .fetch_add(lines_lost_with(line), Ordering::Relaxed);
            }
        }
    }

    fn give_up_unwritten(&mut self) {
        let lines = lines_of(&self.unwritten).map(lines_lost_with).sum();
        self.unwritten.clear();
        self.lost.fetch_add(lines, Ordering::Relaxed);
    }

    fn note_lost_lines(&mut self) {
        if self.is_full() {
            return;
        }
        let count = self.lost.swap(0, Ordering::Relaxed);
        if count == 0 {
            return;
        }
        let line = Line::of_lost_lines(self.clock.unix_millis(), count);
        if !line.is_some_and(|line| self.accept(&line)) {
            self.lost.fetch_add(count, Ordering::Relaxed);
        } else if let Some(unreported) = self.due(Trouble::LinesLost) {
            tracing::warn!(count, unreported, "dropped lines of the access log");
        }
    }

    fn note_omitted_lines(&mut self) {
        let now = tokio::time::Instant::now();
        self.limiter.forget_quiet_sources(now);
        if self.is_full() {
            return;
        }
        let due = self.limiter.take_due(now);
        self.record_omissions(due);
        if self.limiter.has_omissions() {
            self.write_soon();
        }
    }

    fn record_omissions(&mut self, omissions: Vec<(SourceKey, Omission)>) {
        for (source, omission) in omissions {
            let line = Line::of_omitted_lines(self.clock.unix_millis(), source, omission);
            if !line.is_some_and(|line| self.accept(&line)) {
                self.lost.fetch_add(omission.count, Ordering::Relaxed);
            }
        }
    }

    fn finish(mut self) {
        let omissions = self.limiter.take_all();
        self.record_omissions(omissions);
        self.write_out();
        if !self.unwritten.is_empty() {
            self.write_out();
        }
        self.sync();
        let is_cut_short = !self.unwritten.is_empty();
        self.give_up_unwritten();
        let lines = self.lost.load(Ordering::Relaxed);
        if is_cut_short {
            tracing::error!(
                lines,
                "stopping without writing the last lines of the access log"
            );
        } else if lines > 0 {
            tracing::warn!(
                lines,
                "stopping with dropped lines that the access log does not mention"
            );
        }
    }

    fn sync(&mut self) {
        if let Some(today) = &self.file
            && let Err(error) = today.file.sync_data()
            && let Some(unreported) = self.due(Trouble::CannotSync)
        {
            tracing::error!(%error, unreported, "cannot sync the access log to the disk");
        }
    }

    fn remove_older_files(&mut self) {
        if let Err(error) = self.files.remove_older(self.day)
            && let Some(unreported) = self.due(Trouble::CannotRemove)
        {
            tracing::warn!(%error, unreported, "cannot remove old files of the access log");
        }
    }

    fn report_full_file(&mut self) {
        if let Some(unreported) = self.due(Trouble::FileFull) {
            tracing::warn!(
                max_mib = self.limit.mib,
                unreported,
                "access log file of the day is full; dropping lines until the next day"
            );
        }
    }

    fn report_failed_write(&mut self, error: &io::Error) {
        if let Some(unreported) = self.due(Trouble::CannotWrite) {
            tracing::error!(%error, unreported, "cannot write the access log; retrying");
        }
    }

    fn due(&mut self, trouble: Trouble) -> Option<u64> {
        self.reports.due(trouble, tokio::time::Instant::now())
    }
}

fn as_u64(len: usize) -> u64 {
    u64::try_from(len).unwrap_or(u64::MAX)
}

fn lines_of(text: &[u8]) -> impl Iterator<Item = &[u8]> {
    text.split_inclusive(|byte| *byte == b'\n')
}

fn write_as_much_as_possible(file: &mut impl Write, bytes: &[u8]) -> (usize, io::Result<()>) {
    let mut written = 0;
    while let Some(rest) = bytes.get(written..).filter(|rest| !rest.is_empty()) {
        match file.write(rest) {
            Ok(0) => return (written, Err(ErrorKind::WriteZero.into())),
            Ok(len) => written += len,
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return (written, Err(error)),
        }
    }
    (written, Ok(()))
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::mpsc::{SyncSender, sync_channel};

    use super::*;
    use crate::client_address::Source;
    use crate::rate::RateLimit;
    use crate::test_support::{TemporaryDir, lines_logged_by, temporary_dir};

    const LAST_MOMENT: u64 = 1_798_070_399_999;
    const DAY: u64 = 86_400_000;
    const PATIENCE: Duration = Duration::from_secs(20);

    struct Bench {
        recorder: Recorder,
        lines: SyncSender<Line>,
        lost: Arc<AtomicU64>,
        limiter: LineLimiter,
        now: Arc<AtomicU64>,
        dir: TemporaryDir,
    }

    fn bench_in(dir: TemporaryDir, keep_days: u32) -> Bench {
        bench_with_limit(dir, keep_days, 0)
    }

    fn bench_with_limit(dir: TemporaryDir, keep_days: u32, max_mib: u64) -> Bench {
        let now = Arc::new(AtomicU64::new(LAST_MOMENT));
        let lost = Arc::new(AtomicU64::new(0));
        let (lines, incoming) = sync_channel(100_000);
        let files = DayFiles::in_folder(dir.path(), keep_days).unwrap();
        let clock = Clock::showing(Arc::clone(&now));
        let limiter = LineLimiter::new(RateLimit {
            per_sec: 1,
            burst: 1,
        });
        Bench {
            recorder: Recorder::new(
                incoming,
                Arc::clone(&lost),
                limiter.clone(),
                clock,
                files,
                SizeLimit::of_mib(max_mib),
            )
            .unwrap(),
            lines,
            lost,
            limiter,
            now,
            dir,
        }
    }

    fn line(unix_millis: u64, count: u64) -> Line {
        Line::of_lost_lines(unix_millis, count).unwrap()
    }

    fn counts_in(folder: &Path, day: &str) -> Vec<u64> {
        let path = folder.join(format!("access-{day}.jsonl"));
        std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|line| {
                let line: serde_json::Value = serde_json::from_str(line).unwrap();
                line["count"].as_u64().unwrap()
            })
            .collect()
    }

    #[test]
    fn 日付変更で次のファイルへ切り替え_再起動時は同日ファイルに追記する() {
        let first = bench_in(temporary_dir(), 0);
        for (time, count) in [(LAST_MOMENT, 1), (LAST_MOMENT + 1, 2), (LAST_MOMENT + 2, 3)] {
            first.lines.send(line(time, count)).unwrap();
        }
        drop(first.lines);
        first.recorder.run();
        assert_eq!(counts_in(first.dir.path(), "2026-12-23"), [1]);
        assert_eq!(counts_in(first.dir.path(), "2026-12-24"), [2, 3]);

        let second = bench_in(first.dir, 0);
        second.lines.send(line(LAST_MOMENT, 4)).unwrap();
        drop(second.lines);
        second.recorder.run();
        assert_eq!(counts_in(second.dir.path(), "2026-12-23"), [1, 4]);
    }

    #[test]
    fn 行が届かなくても時計の日付変更でファイルを切り替え_古いファイルを削除する() {
        let dir = temporary_dir();
        let old = dir.path().join("access-2026-12-20.jsonl");
        let kept = dir.path().join("access-2026-12-21.jsonl");
        let older = dir.path().join("access-2026-12-19.jsonl");
        for path in [&old, &kept, &older] {
            std::fs::write(path, "").unwrap();
        }
        let mut bench = bench_in(dir, 3);
        assert!(old.exists() && !older.exists());

        bench.recorder.take(&line(LAST_MOMENT, 1));
        bench.recorder.follow_the_clock();
        assert_eq!(counts_in(bench.dir.path(), "2026-12-23"), [0; 0]);

        bench.now.store(LAST_MOMENT + 1, Ordering::Relaxed);
        bench.recorder.follow_the_clock();
        assert_eq!(counts_in(bench.dir.path(), "2026-12-23"), [1]);
        assert_eq!(counts_in(bench.dir.path(), "2026-12-24"), [0; 0]);
        assert!(!old.exists() && kept.exists());

        bench.now.store(LAST_MOMENT + DAY + 1, Ordering::Relaxed);
        bench.recorder.follow_the_clock();
        assert!(!kept.exists());
    }

    #[test]
    fn 規定量に達するか規定時間が経過するまで書き出さない() {
        let mut bench = bench_in(temporary_dir(), 0);
        let now = Instant::now();
        assert!(!bench.recorder.is_time_to_write(now + WRITE_EVERY * 10));
        bench.recorder.take(&line(LAST_MOMENT, 1));
        assert!(!bench.recorder.is_time_to_write(now));
        assert!(bench.recorder.is_time_to_write(now + WRITE_EVERY * 10));
        while bench.recorder.unwritten.len() < WRITE_AT_BYTES {
            assert!(!bench.recorder.is_time_to_write(now));
            bench.recorder.take(&line(LAST_MOMENT, 1));
        }
        assert!(bench.recorder.is_time_to_write(now));

        bench.recorder.write_out();
        assert!(bench.recorder.unwritten.is_empty());
        assert!(!bench.recorder.is_time_to_write(now + WRITE_EVERY * 10));
    }

    #[test]
    fn 停止しなくても待機後に書き出される() {
        let bench = bench_in(temporary_dir(), 0);
        let running = std::thread::spawn(move || bench.recorder.run());
        bench.lines.send(line(LAST_MOMENT, 5)).unwrap();
        let deadline = Instant::now() + PATIENCE;
        while counts_in(bench.dir.path(), "2026-12-23").is_empty() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(bench.lines);
        running.join().unwrap();
        assert_eq!(counts_in(bench.dir.path(), "2026-12-23"), [5]);
    }

    #[test]
    fn 書き込み失敗中は上限まで保持して超過分を計上し_復旧後に記録を続ける() {
        let mut bench = bench_in(temporary_dir(), 0);
        let path = bench.dir.path().join("access-2026-12-23.jsonl");
        bench.recorder.file.as_mut().unwrap().file = File::open(&path).unwrap();
        let one = line(LAST_MOMENT, 1);
        let fitting = MAX_UNWRITTEN_BYTES.div_ceil(one.json.len());
        for _ in 0..fitting + 5 {
            bench.recorder.take(&one);
        }
        assert_eq!(bench.lost.load(Ordering::Relaxed), 5);

        bench.recorder.write_out();
        assert!(bench.recorder.is_failing);
        assert!(!bench.recorder.is_time_to_write(Instant::now()));
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 0);

        bench.recorder.file = None;
        bench.recorder.write_out();
        assert!(!bench.recorder.is_failing);
        bench.recorder.finish();
        let counts = counts_in(bench.dir.path(), "2026-12-23");
        assert_eq!(counts.len(), fitting + 1);
        assert_eq!(counts.last(), Some(&5));
    }

    #[test]
    fn 書き込み失敗のまま日付が変わったら_書けなかった行を破棄件数として計上する() {
        let mut bench = bench_in(temporary_dir(), 0);
        let path = bench.dir.path().join("access-2026-12-23.jsonl");
        bench.recorder.file.as_mut().unwrap().file = File::open(&path).unwrap();
        for _ in 0..3 {
            bench.recorder.take(&line(LAST_MOMENT, 1));
        }
        bench.now.store(LAST_MOMENT + 1, Ordering::Relaxed);
        bench.recorder.follow_the_clock();
        assert!(bench.recorder.write_at.is_some());
        bench.recorder.write_out();
        bench.recorder.finish();
        assert_eq!(counts_in(bench.dir.path(), "2026-12-24"), [3]);
    }

    const PER_MIB: usize = 1024 * 1024;
    const TODAY: &str = "2026-12-23";
    const TOMORROW: &str = "2026-12-24";

    fn path_of_today(dir: &TemporaryDir) -> std::path::PathBuf {
        dir.path().join(format!("access-{TODAY}.jsonl"))
    }

    fn folder_with_file_of(len: usize) -> TemporaryDir {
        let dir = temporary_dir();
        let text = format!("{}\n", "x".repeat(len - 1));
        std::fs::write(path_of_today(&dir), text).unwrap();
        dir
    }

    fn mark(max_mib: u64) -> String {
        let line = Line::of_full_file(LAST_MOMENT, max_mib).unwrap();
        String::from_utf8(line.json).unwrap()
    }

    fn added_to(dir: &TemporaryDir, len: usize) -> String {
        std::fs::read_to_string(path_of_today(dir)).unwrap()[len..].to_owned()
    }

    fn run_with_lines(bench: Bench, lines: usize) -> (TemporaryDir, u64) {
        for _ in 0..lines {
            bench.lines.send(line(LAST_MOMENT, 1)).unwrap();
        }
        drop(bench.lines);
        bench.recorder.run();
        (bench.dir, bench.lost.load(Ordering::Relaxed))
    }

    #[test]
    fn 上限に達すると_マーカー行を_1_行だけ書いて残りを破棄し_再起動しても重ねて書かない() {
        const SENT: usize = 20_000;
        let one = line(LAST_MOMENT, 1).json.len();
        let fitting = PER_MIB / one;
        assert!(fitting + 100 < SENT);

        let (dir, lost) = run_with_lines(bench_with_limit(temporary_dir(), 0, 1), SENT);
        assert_eq!(lost, u64::try_from(SENT - fitting).unwrap());
        let first = std::fs::read_to_string(path_of_today(&dir)).unwrap();
        assert_eq!(first.len(), fitting * one + mark(1).len());
        assert!(first.ends_with(&mark(1)));
        assert_eq!(first.matches("\"full\"").count(), 1);

        let (dir, lost) = run_with_lines(bench_with_limit(dir, 0, 1), 5);
        assert_eq!(lost, 5);
        assert_eq!(added_to(&dir, 0), first);

        let (dir, lost) = run_with_lines(bench_with_limit(dir, 0, 2), 5);
        assert_eq!(lost, 0);
        assert_eq!(added_to(&dir, first.len()).lines().count(), 5);
    }

    #[test]
    fn 上限を_0_にすると_無制限に書き込む() {
        let (dir, lost) = run_with_lines(bench_with_limit(temporary_dir(), 0, 0), 20_000);
        assert_eq!(lost, 0);
        assert_eq!(counts_in(dir.path(), TODAY).len(), 20_000);

        let dir = folder_with_file_of(3 * PER_MIB);
        std::fs::write(path_of_today(&dir), mark(1)).unwrap();
        let (dir, lost) = run_with_lines(bench_with_limit(dir, 0, 0), 5);
        assert_eq!(lost, 0);
        assert_eq!(added_to(&dir, mark(1).len()).lines().count(), 5);
    }

    #[test]
    fn 上限ちょうどまで書き込み_1_バイトでも超えるなら書き込まない() {
        let one = line(LAST_MOMENT, 1).json.len();
        let written = String::from_utf8(line(LAST_MOMENT, 1).json).unwrap();
        for (len, expected, expected_lost) in [
            (PER_MIB - one, written, 0),
            (PER_MIB - one + 1, mark(1), 1),
            (PER_MIB, mark(1), 1),
            (PER_MIB + 1000, mark(1), 1),
        ] {
            let dir = folder_with_file_of(len);
            let (dir, lost) = run_with_lines(bench_with_limit(dir, 0, 1), 1);
            assert_eq!((added_to(&dir, len), lost), (expected, expected_lost));
        }
    }

    #[test]
    fn 途中で切れたマーカー行は_行を終端してから書き直す() {
        let cut_short = &mark(1)[..20];
        let dir = temporary_dir();
        let text = format!("{}\n{cut_short}", "x".repeat(PER_MIB));
        std::fs::write(path_of_today(&dir), &text).unwrap();
        let (dir, _) = run_with_lines(bench_with_limit(dir, 0, 1), 1);
        assert_eq!(added_to(&dir, text.len()), format!("\n{}", mark(1)));
    }

    #[test]
    fn 日付が変わると書き込みを再開し_破棄件数を持ち越して記録する() {
        for a_line_comes in [true, false] {
            let dir = folder_with_file_of(PER_MIB);
            let mut bench = bench_with_limit(dir, 0, 1);
            for _ in 0..7 {
                bench.recorder.take(&line(LAST_MOMENT, 1));
                bench.recorder.write_out();
            }
            assert_eq!(added_to(&bench.dir, PER_MIB), mark(1));
            assert_eq!(bench.lost.load(Ordering::Relaxed), 7);

            bench.now.store(LAST_MOMENT + 1, Ordering::Relaxed);
            if a_line_comes {
                bench.recorder.take(&line(LAST_MOMENT + 1, 100));
            } else {
                bench.recorder.follow_the_clock();
            }
            let later = Instant::now() + WRITE_EVERY * 2;
            assert!(bench.recorder.is_time_to_write(later));
            bench.recorder.write_out();
            bench.recorder.finish();
            let expected: &[u64] = if a_line_comes { &[100, 7] } else { &[7] };
            assert_eq!(counts_in(bench.dir.path(), TOMORROW), expected);
            assert_eq!(bench.lost.load(Ordering::Relaxed), 0);
        }
    }

    #[test]
    fn 破棄件数の行が上限に収まらなければ_マーカー行を書いて_件数を持ち越す() {
        let mut bench = bench_with_limit(folder_with_file_of(PER_MIB), 0, 1);
        bench.lost.store(7, Ordering::Relaxed);
        bench.recorder.write_out();
        bench.recorder.write_out();
        assert_eq!(added_to(&bench.dir, PER_MIB), mark(1));
        assert_eq!(bench.lost.load(Ordering::Relaxed), 7);
    }

    #[test]
    fn 後から開けたファイルにも上限を適用する() {
        let one = line(LAST_MOMENT, 1).json.len();
        let len = PER_MIB - one * 2;
        let mut bench = bench_with_limit(folder_with_file_of(len), 0, 1);
        bench.recorder.file = None;
        for _ in 0..5 {
            bench.recorder.take(&line(LAST_MOMENT, 1));
        }
        bench.recorder.write_out();
        let added = added_to(&bench.dir, len);
        assert_eq!(added.lines().count(), 3);
        assert!(added.ends_with(&mark(1)));
        assert_eq!(bench.lost.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn 書き込めずに破棄するとき_破棄件数の行の中の件数も_持ち越す() {
        let mut bench = bench_with_limit(folder_with_file_of(PER_MIB - 100), 0, 1);
        let read_only = File::open(path_of_today(&bench.dir)).unwrap();
        bench.recorder.file.as_mut().unwrap().file = read_only;
        bench.recorder.take(&line(LAST_MOMENT, 40));
        bench.recorder.take(&line(LAST_MOMENT, 1));
        assert!(bench.recorder.is_full());
        bench.now.store(LAST_MOMENT + 1, Ordering::Relaxed);
        bench.recorder.follow_the_clock();
        bench.recorder.write_out();
        bench.recorder.finish();
        assert_eq!(counts_in(bench.dir.path(), TOMORROW), [41]);
    }

    fn omit_lines(limiter: &LineLimiter, count: usize) {
        let source = Source::from(std::net::IpAddr::from([192, 0, 2, 1]));
        let now = tokio::time::Instant::now();
        let omitted = (0..=count).filter(|_| !limiter.allows_line(source, now, LAST_MOMENT));
        assert_eq!(omitted.count(), count);
    }

    #[test]
    fn 上限に達した日に省略した件数は_翌日のファイルに書き出す() {
        let bench = bench_with_limit(folder_with_file_of(1024 * 1024), 0, 1);
        omit_lines(&bench.limiter, 3);
        let mut recorder = bench.recorder;
        recorder.take(&line(LAST_MOMENT, 1));
        recorder.write_out();
        assert!(recorder.is_full());
        assert!(bench.limiter.has_omissions());
        bench.now.store(LAST_MOMENT + 1, Ordering::Relaxed);
        recorder.follow_the_clock();
        assert!(recorder.write_at.is_some());
        drop(bench.lines);
        recorder.run();
        assert_eq!(counts_in(bench.dir.path(), "2026-12-24"), [3, 1]);
        assert!(!bench.limiter.has_omissions());
    }

    #[test]
    fn 省略した件数の行を書けなければ_破棄件数に加える() {
        let bench = bench_with_limit(folder_with_file_of(1024 * 1024), 0, 1);
        omit_lines(&bench.limiter, 3);
        let (_dir, lost) = run_with_lines(bench, 1);
        assert_eq!(lost, 4);
    }

    #[test]
    fn 上限に達したことと_記録できなかった件数を_ログに_1_回だけ出力する() {
        const FULL: &str = "WARN access log file of the day is full; dropping lines until the next day max_mib=1 unreported=0";
        const LEFT: &str =
            "WARN stopping with dropped lines that the access log does not mention lines=5";
        let mut dir = folder_with_file_of(PER_MIB);
        for _ in 0..2 {
            let mut left = None;
            let logged = lines_logged_by(|| {
                left = Some(run_with_lines(bench_with_limit(dir, 0, 1), 5).0);
            });
            assert_eq!(logged, [FULL, LEFT]);
            dir = left.unwrap();
        }
        let logged = lines_logged_by(|| {
            run_with_lines(bench_with_limit(temporary_dir(), 0, 1), 5);
        });
        assert_eq!(logged, [""; 0]);
    }

    struct Stingy {
        taken: Vec<u8>,
        room: usize,
    }

    impl Write for Stingy {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let len = bytes.len().min(3).min(self.room);
            if len == 0 {
                return Err(ErrorKind::StorageFull.into());
            }
            self.taken.extend_from_slice(&bytes[..len]);
            self.room -= len;
            Ok(len)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn 部分書き込み時は書き込めたバイト数を返す() {
        let mut file = Stingy {
            taken: Vec::new(),
            room: 7,
        };
        let (written, result) = write_as_much_as_possible(&mut file, b"0123456789");
        assert_eq!((written, file.taken.as_slice()), (7, b"0123456".as_slice()));
        assert_eq!(result.unwrap_err().kind(), ErrorKind::StorageFull);

        file.room = 100;
        let (written, result) = write_as_much_as_possible(&mut file, b"789");
        assert_eq!(
            (written, file.taken.as_slice()),
            (3, b"0123456789".as_slice())
        );
        assert!(result.is_ok());
    }
}
