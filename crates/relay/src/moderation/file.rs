use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

use super::state::{InvalidState, State};

const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
const UNFINISHED: &str = ".unfinished";
#[cfg(unix)]
const FILE_MODE: u32 = 0o600;

#[derive(Debug, thiserror::Error)]
#[error("cannot use the management state file ({path}): {source}")]
pub struct StateFileError {
    path: PathBuf,
    source: StateFileTrouble,
}

#[derive(Debug, thiserror::Error)]
pub enum StateFileTrouble {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("not in the expected format: {0}")]
    Format(#[from] serde_json::Error),
    #[error(transparent)]
    Invalid(#[from] InvalidState),
    #[error("larger than {MAX_FILE_BYTES} bytes")]
    TooLarge,
}

#[derive(Debug)]
pub struct StateFile {
    path: PathBuf,
}

impl StateFile {
    pub fn at(path: &Path) -> Self {
        Self {
            path: path.to_owned(),
        }
    }

    pub fn load(&self) -> Result<Option<State>, StateFileError> {
        self.read().map_err(|source| self.failed(source))
    }

    pub fn save(&self, state: &State) -> Result<(), StateFileError> {
        self.write(state).map_err(|source| self.failed(source))
    }

    pub fn create(&self, state: &State) -> Result<(), StateFileError> {
        std::fs::create_dir_all(self.folder())
            .map_err(|source| self.failed(source.into()))
            .and_then(|()| self.save(state))
    }

    fn failed(&self, source: StateFileTrouble) -> StateFileError {
        StateFileError {
            path: self.path.clone(),
            source,
        }
    }

    fn folder(&self) -> &Path {
        match self.path.parent() {
            Some(folder) if !folder.as_os_str().is_empty() => folder,
            _ => Path::new("."),
        }
    }

    fn read(&self) -> Result<Option<State>, StateFileTrouble> {
        let file = match File::open(&self.path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let mut json = Vec::new();
        file.take(MAX_FILE_BYTES + 1).read_to_end(&mut json)?;
        check_size(&json)?;
        let state: State = serde_json::from_slice(&json)?;
        state.check()?;
        Ok(Some(state))
    }

    fn write(&self, state: &State) -> Result<(), StateFileTrouble> {
        state.check()?;
        let mut json = serde_json::to_vec_pretty(state)?;
        json.push(b'\n');
        check_size(&json)?;
        let unfinished = self.unfinished();
        let written = write_and_sync(&unfinished, &json)
            .and_then(|()| std::fs::rename(&unfinished, &self.path));
        if let Err(error) = written {
            let _ = std::fs::remove_file(&unfinished);
            return Err(error.into());
        }
        if let Err(error) = sync_folder(self.folder()) {
            tracing::warn!(
                path = %self.path.display(),
                %error,
                "saved the management state, but it may be lost if the machine stops now"
            );
        }
        Ok(())
    }

    fn unfinished(&self) -> PathBuf {
        let mut path = OsString::from(&self.path);
        path.push(UNFINISHED);
        path.into()
    }
}

fn check_size(json: &[u8]) -> Result<(), StateFileTrouble> {
    match u64::try_from(json.len()) {
        Ok(len) if len <= MAX_FILE_BYTES => Ok(()),
        _ => Err(StateFileTrouble::TooLarge),
    }
}

fn write_and_sync(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, FILE_MODE);
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

#[cfg(unix)]
fn sync_folder(folder: &Path) -> io::Result<()> {
    File::open(folder)?.sync_all()
}

#[cfg(not(unix))]
fn sync_folder(_: &Path) -> io::Result<()> {
    Ok(())
}
