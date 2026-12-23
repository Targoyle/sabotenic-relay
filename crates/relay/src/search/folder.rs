use std::fs::{File, TryLockError};
use std::io::{self, Read, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};

const LOCK: &str = "lock";
const SETTINGS: &str = "settings";
const SEGMENT: &str = "segment";
const UNFINISHED: &str = "unfinished";
const LEAST_WRITE_BYTES: usize = 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum FolderError {
    #[error("cannot use the search index folder ({path}): {source}")]
    Io { path: PathBuf, source: io::Error },
    #[error("another process is using the search index folder ({0})")]
    InUse(PathBuf),
}

#[derive(Debug)]
pub struct Folder {
    path: PathBuf,
    _lock: File,
}

impl Folder {
    pub fn open(path: &Path, kinds: &[u16]) -> Result<Self, FolderError> {
        let failed = |source| FolderError::Io {
            path: path.to_owned(),
            source,
        };
        std::fs::create_dir_all(path).map_err(failed)?;
        let lock = File::create(path.join(LOCK)).map_err(failed)?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(FolderError::InUse(path.to_owned())),
            Err(TryLockError::Error(source)) => return Err(failed(source)),
        }
        let folder = Self {
            path: path.to_owned(),
            _lock: lock,
        };
        folder.remove_unfinished().map_err(failed)?;
        folder
            .start_over_if_settings_changed(kinds)
            .map_err(failed)?;
        Ok(folder)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn file_names(&self) -> io::Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in std::fs::read_dir(&self.path)? {
            names.extend(entry?.file_name().into_string());
        }
        Ok(names)
    }

    fn remove_unfinished(&self) -> io::Result<()> {
        for name in self.file_names()? {
            if name
                .strip_suffix(UNFINISHED)
                .is_some_and(|stem| stem.ends_with('.'))
            {
                std::fs::remove_file(self.path.join(name))?;
            }
        }
        Ok(())
    }

    fn start_over_if_settings_changed(&self, kinds: &[u16]) -> io::Result<()> {
        let wanted = format!("kinds = {kinds:?}\n");
        if has_exactly(&self.path.join(SETTINGS), wanted.as_bytes())? {
            return Ok(());
        }
        for serials in self.segments()? {
            self.remove(&serials)?;
        }
        let mut settings = self.create(SETTINGS.to_owned())?;
        settings.write(wanted.as_bytes())?;
        settings.finish()
    }

    pub fn segments(&self) -> io::Result<Vec<Range<u64>>> {
        let names = self.file_names()?;
        Ok(names.iter().filter_map(|name| parse_name(name)).collect())
    }

    pub fn path_of(&self, serials: &Range<u64>) -> PathBuf {
        self.path.join(name_of(serials))
    }

    pub fn remove(&self, serials: &Range<u64>) -> io::Result<()> {
        std::fs::remove_file(self.path_of(serials))
    }

    pub fn create_segment(&self, serials: &Range<u64>) -> io::Result<NewFile> {
        self.create(name_of(serials))
    }

    fn create(&self, name: String) -> io::Result<NewFile> {
        let unfinished = self.path.join(format!("{name}.{UNFINISHED}"));
        Ok(NewFile {
            file: File::create(&unfinished)?,
            waiting: Vec::new(),
            unfinished,
            finished: self.path.join(name),
        })
    }
}

fn has_exactly(path: &Path, wanted: &[u8]) -> io::Result<bool> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    let mut found = Vec::new();
    let most = u64::try_from(wanted.len()).unwrap_or(u64::MAX);
    file.take(most.saturating_add(1)).read_to_end(&mut found)?;
    Ok(found == wanted)
}

fn name_of(serials: &Range<u64>) -> String {
    format!("{:020}-{:020}.{SEGMENT}", serials.start, serials.end)
}

pub fn has_segments(folder: &Path) -> io::Result<bool> {
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    for entry in entries {
        if entry?.file_name().to_str().and_then(parse_name).is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

fn parse_name(name: &str) -> Option<Range<u64>> {
    let (start, end) = name
        .strip_suffix(SEGMENT)?
        .strip_suffix('.')?
        .split_once('-')?;
    let serials = start.parse().ok()?..end.parse().ok()?;
    (serials.start < serials.end && name_of(&serials) == name).then_some(serials)
}

#[derive(Debug)]
pub struct NewFile {
    file: File,
    waiting: Vec<u8>,
    unfinished: PathBuf,
    finished: PathBuf,
}

impl NewFile {
    pub fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.waiting.is_empty() && bytes.len() >= LEAST_WRITE_BYTES {
            return self.file.write_all(bytes);
        }
        self.waiting.extend_from_slice(bytes);
        if self.waiting.len() >= LEAST_WRITE_BYTES {
            self.file.write_all(&self.waiting)?;
            self.waiting.clear();
        }
        Ok(())
    }

    pub fn finish(self) -> io::Result<()> {
        let Self {
            mut file,
            waiting,
            unfinished,
            finished,
        } = self;
        file.write_all(&waiting)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&unfinished, &finished)?;
        sync_folder_of(&finished)
    }

    pub fn discard(self) {
        let Self {
            file, unfinished, ..
        } = self;
        drop(file);
        let _ = std::fs::remove_file(unfinished);
    }
}

#[cfg(unix)]
fn sync_folder_of(path: &Path) -> io::Result<()> {
    path.parent()
        .map_or(Ok(()), |folder| File::open(folder)?.sync_all())
}

#[cfg(not(unix))]
fn sync_folder_of(_: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::temporary_dir;

    fn names(path: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(path)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn write(folder: &Folder, serials: Range<u64>, bytes: &[u8]) {
        let mut file = folder.create_segment(&serials).unwrap();
        file.write(bytes).unwrap();
        file.finish().unwrap();
    }

    #[test]
    fn 書き込み完了後にリネームしたものだけがセグメントとして見える() {
        let dir = temporary_dir();
        let folder = Folder::open(dir.path(), &[1]).unwrap();
        let mut file = folder.create_segment(&(1..5)).unwrap();
        file.write(b"abc").unwrap();
        assert!(folder.segments().unwrap().is_empty());
        file.write(&vec![b'x'; LEAST_WRITE_BYTES]).unwrap();
        file.write(b"end").unwrap();
        file.finish().unwrap();
        assert!(folder.segments().unwrap().iter().eq([&(1..5)]));
        let written = std::fs::read(folder.path_of(&(1..5))).unwrap();
        assert_eq!(written.len(), LEAST_WRITE_BYTES + 6);
        assert!(written.starts_with(b"abcx") && written.ends_with(b"xend"));
    }

    #[test]
    fn オープン時に書きかけファイルを削除し_管理外のファイルには触れない() {
        let dir = temporary_dir();
        let folder = Folder::open(dir.path(), &[1]).unwrap();
        write(&folder, 1..5, b"kept");
        let file = folder.create_segment(&(5..9)).unwrap();
        drop((file, folder));
        let strangers = [
            "5-1.segment",
            "1-5.segment",
            "memo.segment",
            "unfinished",
            "-.segment",
        ];
        for name in strangers {
            std::fs::write(dir.path().join(name), b"?").unwrap();
        }

        let folder = Folder::open(dir.path(), &[1]).unwrap();
        assert!(folder.segments().unwrap().iter().eq([&(1..5)]));
        let names = names(dir.path());
        assert_eq!(names.len(), 3 + strangers.len(), "{names:?}");
    }

    #[test]
    fn 対象_kind_の変更や設定ファイル読取不能時はセグメントをすべて破棄する() {
        let dir = temporary_dir();
        let segments_after = |kinds: &[u16]| {
            let folder = Folder::open(dir.path(), kinds).unwrap();
            let segments = folder.segments().unwrap().len();
            write(&folder, 1..5, b"x");
            segments
        };
        assert_eq!(segments_after(&[1]), 0);
        assert_eq!(segments_after(&[1]), 1);
        assert_eq!(segments_after(&[1, 30023]), 0);
        assert_eq!(segments_after(&[1, 30023]), 1);
        assert_eq!(segments_after(&[1]), 0);
        std::fs::write(dir.path().join(SETTINGS), b"kinds = [1]\n ").unwrap();
        assert_eq!(segments_after(&[1]), 0);
        std::fs::remove_file(dir.path().join(SETTINGS)).unwrap();
        assert_eq!(segments_after(&[1]), 0);
        assert_eq!(segments_after(&[1]), 1);
    }

    #[test]
    fn 同一ディレクトリを_2_つ同時には開けない() {
        let dir = temporary_dir();
        let first = Folder::open(dir.path(), &[1]).unwrap();
        assert!(matches!(
            Folder::open(dir.path(), &[1]),
            Err(FolderError::InUse(_))
        ));
        drop(first);
        Folder::open(dir.path(), &[1]).unwrap();
    }

    #[test]
    fn 書くのをやめたら_ファイルを残さない() {
        let dir = temporary_dir();
        let folder = Folder::open(dir.path(), &[1]).unwrap();
        let mut file = folder.create_segment(&(1..5)).unwrap();
        file.write(b"abc").unwrap();
        file.discard();
        assert_eq!(names(dir.path()), [LOCK, SETTINGS]);
    }
}
