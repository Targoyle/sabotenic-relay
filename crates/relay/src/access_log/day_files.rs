use std::fs::{DirBuilder, DirEntry, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use super::utc::Day;

const NAME_START: &str = "access-";
const NAME_END: &str = ".jsonl";
const END_BYTES: u64 = 256;
#[cfg(unix)]
const FILE_MODE: u32 = 0o640;
#[cfg(unix)]
const FOLDER_MODE: u32 = 0o750;

#[derive(Debug)]
pub struct DayFile {
    pub file: File,
    pub len: u64,
    pub end: Vec<u8>,
}

#[derive(Debug)]
pub struct DayFiles {
    folder: PathBuf,
    keep_days: u32,
}

impl DayFiles {
    pub fn in_folder(folder: &Path, keep_days: u32) -> io::Result<Self> {
        create_folder(folder)?;
        Ok(Self {
            folder: folder.to_owned(),
            keep_days,
        })
    }

    pub fn open(&self, day: Day) -> io::Result<DayFile> {
        let mut options = OpenOptions::new();
        options.read(true).append(true).create(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, FILE_MODE);
        let mut file = options.open(self.folder.join(name_of(day)))?;
        let (mut len, end) = read_end(&mut file)?;
        if end.last().is_some_and(|last| *last != b'\n') {
            file.write_all(b"\n")?;
            len += 1;
        }
        Ok(DayFile { file, len, end })
    }

    pub fn remove_older(&self, today: Day) -> io::Result<()> {
        if self.keep_days == 0 {
            return Ok(());
        }
        let mut result = Ok(());
        for entry in std::fs::read_dir(&self.folder)? {
            let removed = entry.and_then(|entry| self.remove_if_old(&entry, today));
            result = result.and(removed);
        }
        result
    }

    fn remove_if_old(&self, entry: &DirEntry, today: Day) -> io::Result<()> {
        let day = entry.file_name().to_str().and_then(day_in_name);
        let is_old = day.is_some_and(|day| today.days_since(day) > u64::from(self.keep_days));
        if is_old && entry.file_type()?.is_file() {
            std::fs::remove_file(entry.path())?;
        }
        Ok(())
    }
}

#[cfg(unix)]
fn create_folder(folder: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;

    DirBuilder::new()
        .recursive(true)
        .mode(FOLDER_MODE)
        .create(folder)
}

#[cfg(not(unix))]
fn create_folder(folder: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).create(folder)
}

fn read_end(file: &mut File) -> io::Result<(u64, Vec<u8>)> {
    let len = file.seek(SeekFrom::End(0))?;
    file.seek(SeekFrom::Start(len.saturating_sub(END_BYTES)))?;
    let mut end = Vec::new();
    file.take(END_BYTES).read_to_end(&mut end)?;
    Ok((len, end))
}

fn name_of(day: Day) -> String {
    format!("{NAME_START}{day}{NAME_END}")
}

fn day_in_name(name: &str) -> Option<Day> {
    Day::parse(name.strip_prefix(NAME_START)?.strip_suffix(NAME_END)?)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::test_support::temporary_dir;

    fn day(text: &str) -> Day {
        Day::parse(text).unwrap()
    }

    fn names_in(folder: &Path) -> BTreeSet<String> {
        std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect()
    }

    #[test]
    fn 残す日数より古い日のファイルだけを消し_形の合わない名前には触らない() {
        const TODAY: &str = "2026-03-02";
        let kept = [
            "access-2026-03-03.jsonl",
            "access-2026-03-02.jsonl",
            "access-2026-02-28.jsonl",
            "access-2026-02-27.jsonl",
            "access-2026-02-30.jsonl",
            "access-2020-1-1.jsonl",
            "access-2020-01-01.jsonl.gz",
            "access-2020-01-01.json",
            "old-access-2020-01-01.jsonl",
            "Access-2020-01-01.jsonl",
            "access-.jsonl",
            "notes.txt",
        ];
        let removed = [
            "access-2026-02-26.jsonl",
            "access-2025-12-31.jsonl",
            "access-1970-01-01.jsonl",
        ];
        let folder_with_all = || {
            let dir = temporary_dir();
            for name in kept.iter().chain(&removed) {
                std::fs::write(dir.path().join(name), "{}\n").unwrap();
            }
            std::fs::create_dir(dir.path().join("access-2020-01-02.jsonl")).unwrap();
            dir
        };

        let dir = folder_with_all();
        let before = names_in(dir.path());
        let files = DayFiles::in_folder(dir.path(), 0).unwrap();
        files.remove_older(day(TODAY)).unwrap();
        assert_eq!(names_in(dir.path()), before);

        let files = DayFiles::in_folder(dir.path(), 3).unwrap();
        files.remove_older(day(TODAY)).unwrap();
        let expected = kept
            .iter()
            .chain(&["access-2020-01-02.jsonl"])
            .map(|name| (*name).to_owned())
            .collect();
        assert_eq!(names_in(dir.path()), expected);
    }

    #[test]
    fn 途中で切れた行があれば_行を終わらせてから続きを足す() {
        let dir = temporary_dir();
        let files = DayFiles::in_folder(&dir.path().join("a/b"), 0).unwrap();
        let today = day("2026-12-23");
        let path = dir.path().join("a/b/access-2026-12-23.jsonl");
        let append = |text: &str| {
            let mut opened = files.open(today).unwrap();
            assert_eq!(opened.len, std::fs::metadata(&path).unwrap().len());
            opened.file.write_all(text.as_bytes()).unwrap();
            std::fs::read_to_string(&path).unwrap()
        };
        assert_eq!(append("{}\n"), "{}\n");
        assert_eq!(append("{\"t\":"), "{}\n{\"t\":");
        assert_eq!(append("{}\n"), "{}\n{\"t\":\n{}\n");
    }

    #[test]
    fn 開くときに_長さと終わりの部分を伝える() {
        let dir = temporary_dir();
        let files = DayFiles::in_folder(dir.path(), 0).unwrap();
        let today = day("2026-12-23");
        let path = dir.path().join("access-2026-12-23.jsonl");
        for (text, len, end) in [
            (String::new(), 0, String::new()),
            ("a\nb\n".to_owned(), 4, "a\nb\n".to_owned()),
            ("a\nb".to_owned(), 4, "a\nb".to_owned()),
            (
                format!("{}\nb\n", "a".repeat(1000)),
                1003,
                format!("{}\nb\n", "a".repeat(253)),
            ),
        ] {
            std::fs::write(&path, &text).unwrap();
            let opened = files.open(today).unwrap();
            assert_eq!((opened.len, opened.end), (len, end.into_bytes()));
        }
    }

    #[cfg(unix)]
    #[test]
    fn ファイルとフォルダは_ほかの利用者が読めないように作る() {
        use std::os::unix::fs::PermissionsExt;

        let dir = temporary_dir();
        let folder = dir.path().join("log");
        let files = DayFiles::in_folder(&folder, 0).unwrap();
        files.open(day("2026-12-23")).unwrap();
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let file = folder.join("access-2026-12-23.jsonl");
        for (path, most) in [(folder.as_path(), FOLDER_MODE), (&file, FILE_MODE)] {
            assert_eq!(mode(path) & !most, 0, "{:o}", mode(path));
            assert_eq!(mode(path) & 0o600, 0o600, "{:o}", mode(path));
        }
    }
}
