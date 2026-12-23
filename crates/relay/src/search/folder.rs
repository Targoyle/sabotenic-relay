use std::fmt;
use std::fs::{File, TryLockError};
use std::io::{self, Read, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};

const LOCK: &str = "lock";
const SETTINGS: &str = "settings";
const INSPECTIONS: &str = "inspections";
const SEGMENT: &str = "segment";
const UNFINISHED: &str = "unfinished";
const LEAST_WRITE_BYTES: usize = 1024 * 1024;
const MOST_INSPECTIONS_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SegmentName {
    pub serials: Range<u64>,
    pub revision: u32,
}

impl SegmentName {
    pub fn first(serials: Range<u64>) -> Self {
        Self {
            serials,
            revision: 0,
        }
    }

    pub fn next_revision(&self) -> Self {
        Self {
            serials: self.serials.clone(),
            revision: self.revision.saturating_add(1),
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        let mut numbers = (name.strip_suffix(SEGMENT)?.strip_suffix('.')?).split('-');
        let serials = numbers.next()?.parse().ok()?..numbers.next()?.parse().ok()?;
        let revision = numbers.next().map_or(Some(0), |found| found.parse().ok())?;
        let found = Self { serials, revision };
        let is_usable = found.serials.start < found.serials.end && revision < u32::MAX;
        (is_usable && found.to_string() == name).then_some(found)
    }
}

impl fmt::Display for SegmentName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { serials, revision } = self;
        write!(f, "{:020}-{:020}", serials.start, serials.end)?;
        if *revision > 0 {
            write!(f, "-{revision}")?;
        }
        write!(f, ".{SEGMENT}")
    }
}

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

    fn remove_unfinished(&self) -> io::Result<()> {
        for name in file_names(&self.path)? {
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
        for name in self.segments()? {
            self.remove(&name)?;
        }
        let mut settings = self.create(SETTINGS.to_owned())?;
        settings.write(wanted.as_bytes())?;
        settings.finish()
    }

    pub fn segments(&self) -> io::Result<Vec<SegmentName>> {
        Ok(segments_among(&file_names(&self.path)?))
    }

    pub fn path_of(&self, name: &SegmentName) -> PathBuf {
        self.path.join(name.to_string())
    }

    pub fn remove(&self, name: &SegmentName) -> io::Result<()> {
        std::fs::remove_file(self.path_of(name))
    }

    pub fn create_segment(&self, name: &SegmentName) -> io::Result<NewFile> {
        self.create(name.to_string())
    }

    pub fn read_inspections(&self) -> io::Result<String> {
        let file = match File::open(self.path.join(INSPECTIONS)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(String::new()),
            Err(error) => return Err(error),
        };
        let mut text = String::new();
        file.take(MOST_INSPECTIONS_BYTES)
            .read_to_string(&mut text)?;
        Ok(text)
    }

    pub fn create_inspections(&self) -> io::Result<NewFile> {
        self.create(INSPECTIONS.to_owned())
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

fn file_names(folder: &Path) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(folder)? {
        names.extend(entry?.file_name().into_string());
    }
    Ok(names)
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

fn segments_among(names: &[String]) -> Vec<SegmentName> {
    (names.iter())
        .filter_map(|name| SegmentName::parse(name))
        .collect()
}

pub fn has_segments(folder: &Path) -> io::Result<bool> {
    match file_names(folder) {
        Ok(names) => Ok(!segments_among(&names).is_empty()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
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
        let mut file = folder.create_segment(&SegmentName::first(serials)).unwrap();
        file.write(bytes).unwrap();
        file.finish().unwrap();
    }

    #[test]
    fn 書き込み完了後にリネームしたものだけがセグメントとして見える() {
        let dir = temporary_dir();
        let folder = Folder::open(dir.path(), &[1]).unwrap();
        let name = SegmentName::first(1..5);
        let mut file = folder.create_segment(&name).unwrap();
        file.write(b"abc").unwrap();
        assert!(folder.segments().unwrap().is_empty());
        file.write(&vec![b'x'; LEAST_WRITE_BYTES]).unwrap();
        file.write(b"end").unwrap();
        file.finish().unwrap();
        assert_eq!(folder.segments().unwrap(), std::slice::from_ref(&name));
        let written = std::fs::read(folder.path_of(&name)).unwrap();
        assert_eq!(written.len(), LEAST_WRITE_BYTES + 6);
        assert!(written.starts_with(b"abcx") && written.ends_with(b"xend"));
    }

    #[test]
    fn オープン時に書きかけファイルを削除し_管理外のファイルには触れない() {
        let dir = temporary_dir();
        let folder = Folder::open(dir.path(), &[1]).unwrap();
        write(&folder, 1..5, b"kept");
        let file = (folder.create_segment(&SegmentName::first(5..9))).unwrap();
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
        assert_eq!(folder.segments().unwrap(), [SegmentName::first(1..5)]);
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
    fn ファイル名から範囲と書き直しの回数を読み戻せて_ほかの書き方は認めない() {
        let start = "00000000000000000001";
        let end = "00000000000000000005";
        let first = SegmentName::first(1..5);
        assert_eq!(first.to_string(), format!("{start}-{end}.segment"));
        let second = first.next_revision();
        assert_eq!(second.to_string(), format!("{start}-{end}-1.segment"));
        for name in [&first, &second, &second.next_revision()] {
            assert_eq!(SegmentName::parse(&name.to_string()).as_ref(), Some(name));
        }
        for wrong in [
            format!("{end}-{start}.segment"),
            format!("{start}-{end}-0.segment"),
            format!("{start}-{end}-01.segment"),
            format!("{start}-{end}-1-1.segment"),
            format!("{start}-{end}-{}.segment", u32::MAX),
            format!("{start}-{end}-.segment"),
            format!("{start}-{end}-1.segment.unfinished"),
            format!("{start}.segment"),
            "1-5.segment".to_owned(),
            INSPECTIONS.to_owned(),
        ] {
            assert_eq!(SegmentName::parse(&wrong), None, "{wrong}");
        }
    }

    #[test]
    fn セグメントが残っているかを_使い始めずに調べられる() {
        let dir = temporary_dir();
        let path = dir.path().join("search");
        assert!(!has_segments(&path).unwrap());
        let folder = Folder::open(&path, &[1]).unwrap();
        assert!(!has_segments(&path).unwrap());
        write(&folder, 1..5, b"x");
        assert!(has_segments(&path).unwrap());
    }

    #[test]
    fn 検査の記録は上限の大きさまで読み_無ければ空とみなす() {
        let dir = temporary_dir();
        let folder = Folder::open(dir.path(), &[1]).unwrap();
        assert_eq!(folder.read_inspections().unwrap(), "");
        let mut file = folder.create_inspections().unwrap();
        file.write(b"abc").unwrap();
        file.finish().unwrap();
        assert_eq!(folder.read_inspections().unwrap(), "abc");
        let most = usize::try_from(MOST_INSPECTIONS_BYTES).unwrap();
        std::fs::write(dir.path().join(INSPECTIONS), vec![b'x'; most + 1]).unwrap();
        assert_eq!(folder.read_inspections().unwrap().len(), most);
        std::fs::write(dir.path().join(INSPECTIONS), b"\xFF").unwrap();
        assert!(folder.read_inspections().is_err());
    }

    #[test]
    fn 書くのをやめたら_ファイルを残さない() {
        let dir = temporary_dir();
        let folder = Folder::open(dir.path(), &[1]).unwrap();
        let mut file = (folder.create_segment(&SegmentName::first(1..5))).unwrap();
        file.write(b"abc").unwrap();
        file.discard();
        assert_eq!(names(dir.path()), [LOCK, SETTINGS]);
    }
}
