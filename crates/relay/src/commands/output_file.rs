use std::fs::{File, OpenOptions};
use std::hash::{BuildHasher, RandomState};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Existing {
    Keep,
    Overwrite,
}

#[derive(Debug, thiserror::Error)]
pub enum OutputError {
    #[error("the output file already exists ({0}); use --overwrite to replace it")]
    Exists(PathBuf),
    #[error("cannot write the output file ({path}): {source}")]
    Io { path: PathBuf, source: io::Error },
}

#[derive(Debug)]
pub struct OutputFile {
    file: File,
    unfinished: Unfinished,
    finished: PathBuf,
    existing: Existing,
}

#[derive(Debug)]
struct Unfinished {
    path: PathBuf,
    is_renamed: bool,
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        if !self.is_renamed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

impl OutputFile {
    pub fn create(finished: &Path, existing: Existing) -> Result<Self, OutputError> {
        let failed = |source| failed_on(finished, source);
        refuse_existing(finished, existing)?;
        let name = finished
            .file_name()
            .ok_or_else(|| failed(io::ErrorKind::InvalidInput.into()))?;
        let unique = RandomState::new().hash_one(std::process::id());
        let mut unfinished_name = name.to_owned();
        unfinished_name.push(format!(".{unique:016x}.unfinished"));
        let path = finished.with_file_name(unfinished_name);
        let file = create_private(&path).map_err(failed)?;
        Ok(Self {
            file,
            unfinished: Unfinished {
                path,
                is_renamed: false,
            },
            finished: finished.to_owned(),
            existing,
        })
    }

    pub fn write_all(&mut self, bytes: &[u8]) -> Result<(), OutputError> {
        let written = self.file.write_all(bytes);
        written.map_err(|source| failed_on(&self.finished, source))
    }

    pub fn finish(self) -> Result<(), OutputError> {
        let Self {
            file,
            mut unfinished,
            finished,
            existing,
        } = self;
        let failed = |source| failed_on(&finished, source);
        file.sync_all().map_err(failed)?;
        drop(file);
        refuse_existing(&finished, existing)?;
        std::fs::rename(&unfinished.path, &finished).map_err(failed)?;
        unfinished.is_renamed = true;
        sync_folder_of(&finished).map_err(failed)
    }
}

fn failed_on(path: &Path, source: io::Error) -> OutputError {
    OutputError::Io {
        path: path.to_owned(),
        source,
    }
}

fn refuse_existing(path: &Path, existing: Existing) -> Result<(), OutputError> {
    if existing == Existing::Overwrite {
        return Ok(());
    }
    match path.symlink_metadata() {
        Ok(_) => Err(OutputError::Exists(path.to_owned())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(failed_on(path, error)),
    }
}

fn create_private(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

#[cfg(unix)]
fn sync_folder_of(path: &Path) -> io::Result<()> {
    let folder = match path.parent() {
        Some(folder) if !folder.as_os_str().is_empty() => folder,
        _ => Path::new("."),
    };
    File::open(folder)?.sync_all()
}

#[cfg(not(unix))]
fn sync_folder_of(_: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::temporary_dir;

    fn names(folder: &Path) -> Vec<String> {
        std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect()
    }

    #[test]
    fn 書き終えるまで_出力先の名前のファイルは現れない() {
        let dir = temporary_dir();
        let path = dir.path().join("events.jsonl");
        let mut file = OutputFile::create(&path, Existing::Keep).unwrap();
        file.write_all(b"a\n").unwrap();
        assert!(!path.exists());
        assert_eq!(names(dir.path()).len(), 1);
        file.write_all(b"b\n").unwrap();
        file.finish().unwrap();
        assert_eq!(names(dir.path()), ["events.jsonl"]);
        assert_eq!(std::fs::read(&path).unwrap(), b"a\nb\n");
    }

    #[test]
    fn 途中でやめたら_書きかけのファイルを残さない() {
        let dir = temporary_dir();
        let path = dir.path().join("events.jsonl");
        let mut file = OutputFile::create(&path, Existing::Keep).unwrap();
        file.write_all(b"a\n").unwrap();
        drop(file);
        assert!(names(dir.path()).is_empty());
    }

    #[test]
    fn 既存のファイルは_指定が無ければ上書きしない() {
        let dir = temporary_dir();
        let path = dir.path().join("events.jsonl");
        let late = OutputFile::create(&path, Existing::Keep).unwrap();
        std::fs::write(&path, b"old").unwrap();
        for refused in [
            OutputFile::create(&path, Existing::Keep).map(|_| ()),
            late.finish(),
        ] {
            assert!(matches!(refused, Err(OutputError::Exists(_))));
        }
        assert_eq!(names(dir.path()), ["events.jsonl"]);
        assert_eq!(std::fs::read(&path).unwrap(), b"old");

        let mut file = OutputFile::create(&path, Existing::Overwrite).unwrap();
        file.write_all(b"new").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        file.finish().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
    }

    #[cfg(unix)]
    #[test]
    fn 出力したファイルは_所有者だけが読める() {
        use std::os::unix::fs::PermissionsExt;

        let dir = temporary_dir();
        let path = dir.path().join("events.jsonl");
        let file = OutputFile::create(&path, Existing::Keep).unwrap();
        file.finish().unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
