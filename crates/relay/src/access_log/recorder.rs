use std::fs::File;
use std::io::{self, ErrorKind, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use super::Line;
use super::day_files::DayFiles;
use super::utc::Day;
use crate::clock::Clock;
use crate::repeated::RepeatedReports;

const WRITE_EVERY: Duration = Duration::from_secs(1);
const WRITE_AT_BYTES: usize = 64 * 1024;
const MAX_UNWRITTEN_BYTES: usize = 1024 * 1024;
const CHECK_DATE_EVERY: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Trouble {
    LinesLost,
    CannotWrite,
    CannotSync,
    CannotRemove,
}

#[derive(Debug)]
pub struct Recorder {
    lines: Receiver<Line>,
    lost: Arc<AtomicU64>,
    clock: Clock,
    files: DayFiles,
    day: Day,
    file: Option<File>,
    unwritten: Vec<u8>,
    write_at: Option<Instant>,
    is_failing: bool,
    reports: RepeatedReports<Trouble>,
}

impl Recorder {
    pub(super) fn new(
        lines: Receiver<Line>,
        lost: Arc<AtomicU64>,
        clock: Clock,
        files: DayFiles,
    ) -> io::Result<Self> {
        let day = Day::of(clock.unix_millis());
        let mut recorder = Self {
            lines,
            lost,
            clock,
            day,
            file: Some(files.open(day)?),
            files,
            unwritten: Vec::new(),
            write_at: None,
            is_failing: false,
            reports: RepeatedReports::default(),
        };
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
        if line.day != self.day {
            self.move_to(line.day);
        }
        if self.unwritten.len() >= MAX_UNWRITTEN_BYTES {
            self.lost.fetch_add(1, Ordering::Relaxed);
            return;
        }
        self.unwritten.extend_from_slice(&line.json);
        self.write_soon();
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
        self.file = match self.files.open(day) {
            Ok(file) => Some(file),
            Err(error) => {
                self.report_failed_write(&error);
                None
            }
        };
        self.remove_older_files();
    }

    fn write_out(&mut self) {
        match self.write_unwritten() {
            Ok(()) => {
                self.is_failing = false;
                self.write_at = None;
                self.note_lost_lines();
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
        let file = match &mut self.file {
            Some(file) => file,
            None => self.file.insert(self.files.open(self.day)?),
        };
        let (written, result) = write_as_much_as_possible(file, &self.unwritten);
        self.unwritten.drain(..written.min(self.unwritten.len()));
        result
    }

    fn give_up_unwritten(&mut self) {
        let lines = self.unwritten.iter().filter(|byte| **byte == b'\n').count();
        self.unwritten.clear();
        self.lost
            .fetch_add(u64::try_from(lines).unwrap_or(u64::MAX), Ordering::Relaxed);
        self.write_soon();
    }

    fn note_lost_lines(&mut self) {
        let count = self.lost.swap(0, Ordering::Relaxed);
        if count == 0 {
            return;
        }
        if let Some(unreported) = self.due(Trouble::LinesLost) {
            tracing::warn!(count, unreported, "dropped lines of the access log");
        }
        if let Some(line) = Line::of_lost_lines(self.clock.unix_millis(), count) {
            self.take(&line);
        }
    }

    fn finish(mut self) {
        self.write_out();
        if !self.unwritten.is_empty() {
            self.write_out();
        }
        self.sync();
        if !self.unwritten.is_empty() {
            self.give_up_unwritten();
            let lines = self.lost.load(Ordering::Relaxed);
            tracing::error!(
                lines,
                "stopping without writing the last lines of the access log"
            );
        }
    }

    fn sync(&mut self) {
        if let Some(file) = &self.file
            && let Err(error) = file.sync_data()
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

    fn report_failed_write(&mut self, error: &io::Error) {
        if let Some(unreported) = self.due(Trouble::CannotWrite) {
            tracing::error!(%error, unreported, "cannot write the access log; retrying");
        }
    }

    fn due(&mut self, trouble: Trouble) -> Option<u64> {
        self.reports.due(trouble, tokio::time::Instant::now())
    }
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
    use crate::test_support::{TemporaryDir, temporary_dir};

    const LAST_MOMENT: u64 = 1_798_070_399_999;
    const DAY: u64 = 86_400_000;
    const PATIENCE: Duration = Duration::from_secs(20);

    struct Bench {
        recorder: Recorder,
        lines: SyncSender<Line>,
        lost: Arc<AtomicU64>,
        now: Arc<AtomicU64>,
        dir: TemporaryDir,
    }

    fn bench_in(dir: TemporaryDir, keep_days: u32) -> Bench {
        let now = Arc::new(AtomicU64::new(LAST_MOMENT));
        let lost = Arc::new(AtomicU64::new(0));
        let (lines, incoming) = sync_channel(100_000);
        let files = DayFiles::in_folder(dir.path(), keep_days).unwrap();
        let clock = Clock::showing(Arc::clone(&now));
        Bench {
            recorder: Recorder::new(incoming, Arc::clone(&lost), clock, files).unwrap(),
            lines,
            lost,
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
        bench.recorder.file = Some(File::open(&path).unwrap());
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
        bench.recorder.file = Some(File::open(&path).unwrap());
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
