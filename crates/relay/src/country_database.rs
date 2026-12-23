use std::fs::File;
use std::io::{self, Read};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Mutex, PoisonError, RwLock};
use std::time::{Duration, SystemTime};

use sabotenic_geoip::{CountryCode, CountryDatabase, DatabaseError};

const MAX_FILE_BYTES: u64 = 128 * 1024 * 1024;
pub const CHECK_FOR_UPDATE_EVERY: Duration = Duration::from_secs(60);

#[derive(Debug, thiserror::Error)]
#[error("cannot use the country database ({path}): {reason}")]
pub struct LoadError {
    path: PathBuf,
    reason: LoadFailure,
}

#[derive(Debug, thiserror::Error)]
enum LoadFailure {
    #[error(transparent)]
    Read(#[from] io::Error),
    #[error("not a regular file")]
    NotAFile,
    #[error("too large (the limit is {MAX_FILE_BYTES} bytes)")]
    TooLarge,
    #[error(transparent)]
    Broken(#[from] DatabaseError),
    #[error("contains none of the countries in access.allowed_countries")]
    NoAllowedCountry,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    modified: SystemTime,
    len: u64,
}

type Database = CountryDatabase<Vec<u8>>;

#[derive(Debug)]
pub struct CountryDatabaseFile {
    path: PathBuf,
    allowed: Vec<CountryCode>,
    current: RwLock<Database>,
    stamp: Mutex<FileStamp>,
}

impl CountryDatabaseFile {
    pub fn load(path: &Path, allowed: &[CountryCode]) -> Result<Self, LoadError> {
        let (database, stamp) = read(path, allowed).map_err(|reason| LoadError {
            path: path.to_owned(),
            reason,
        })?;
        Ok(Self {
            path: path.to_owned(),
            allowed: allowed.to_vec(),
            current: RwLock::new(database),
            stamp: Mutex::new(stamp),
        })
    }

    pub fn country(&self, address: IpAddr) -> Result<Option<CountryCode>, DatabaseError> {
        self.current
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .country(address)
    }

    pub fn build_epoch(&self) -> u64 {
        self.current
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .build_epoch()
    }

    pub fn load_again_if_updated(&self) -> Result<bool, LoadError> {
        self.replace_if_updated().map_err(|reason| LoadError {
            path: self.path.clone(),
            reason,
        })
    }

    fn replace_if_updated(&self) -> Result<bool, LoadFailure> {
        let mut known = self.stamp.lock().unwrap_or_else(PoisonError::into_inner);
        if stamp_of(&self.path)? == *known {
            return Ok(false);
        }
        let (fresh, stamp) = read(&self.path, &self.allowed)?;
        let replaced = {
            let mut current = self.current.write().unwrap_or_else(PoisonError::into_inner);
            std::mem::replace(&mut *current, fresh)
        };
        drop(replaced);
        *known = stamp;
        Ok(true)
    }

    pub fn keep_up_to_date(&self, check_every: Duration, stop: &Receiver<()>) {
        while stop.recv_timeout(check_every) == Err(RecvTimeoutError::Timeout) {
            match self.load_again_if_updated() {
                Ok(true) => {
                    let build_epoch = self.build_epoch();
                    tracing::info!(build_epoch, "loaded the updated country database");
                }
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(%error, "cannot load the updated country database; still using the previous one");
                }
            }
        }
    }
}

fn stamp_of(path: &Path) -> Result<FileStamp, LoadFailure> {
    let metadata = std::fs::metadata(path)?;
    if !metadata.is_file() {
        return Err(LoadFailure::NotAFile);
    }
    Ok(FileStamp {
        modified: metadata.modified()?,
        len: metadata.len(),
    })
}

fn read(path: &Path, allowed: &[CountryCode]) -> Result<(Database, FileStamp), LoadFailure> {
    let stamp = stamp_of(path)?;
    if stamp.len > MAX_FILE_BYTES {
        return Err(LoadFailure::TooLarge);
    }
    let mut bytes = Vec::with_capacity(usize::try_from(stamp.len).unwrap_or(0));
    File::open(path)?
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).is_ok_and(|len| len > MAX_FILE_BYTES) {
        return Err(LoadFailure::TooLarge);
    }
    let database = CountryDatabase::open(bytes)?;
    let countries = database.countries()?;
    if !allowed.iter().any(|allowed| countries.contains(allowed)) {
        return Err(LoadFailure::NoAllowedCountry);
    }
    Ok((database, stamp))
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Instant;

    use super::*;
    use crate::test_support::{country, country_database, temporary_dir};

    const PATIENCE: Duration = Duration::from_secs(20);

    fn country_of(file: &CountryDatabaseFile, address: &str) -> Option<CountryCode> {
        file.country(address.parse().unwrap()).unwrap()
    }

    #[test]
    fn 更新されたファイルだけを読み込み_読めない間は前のものを使い続ける() {
        let dir = temporary_dir();
        let path = dir.path().join("country.mmdb");
        std::fs::write(&path, country_database(&[("192.0.2.0", 24, "JP")])).unwrap();
        let file = CountryDatabaseFile::load(&path, &[country("JP")]).unwrap();
        assert_eq!(country_of(&file, "192.0.2.1"), Some(country("JP")));
        assert!(!file.load_again_if_updated().unwrap());

        let fresh = country_database(&[("192.0.2.0", 24, "US"), ("198.51.100.0", 24, "JP")]);
        let elsewhere = country_database(&[("192.0.2.0", 24, "US"), ("198.51.100.0", 24, "FR")]);
        for (bad, reason) in [
            (&fresh[..fresh.len() / 2], "metadata"),
            (&[][..], "metadata"),
            (&elsewhere, "contains none of the countries"),
        ] {
            std::fs::write(&path, bad).unwrap();
            for _ in 0..2 {
                let error = file.load_again_if_updated().unwrap_err().to_string();
                assert!(error.contains(reason), "{error}");
                assert!(error.contains("country.mmdb"), "{error}");
                assert_eq!(country_of(&file, "192.0.2.1"), Some(country("JP")));
            }
        }
        std::fs::remove_file(&path).unwrap();
        assert!(file.load_again_if_updated().is_err());
        std::fs::create_dir(&path).unwrap();
        assert!(file.load_again_if_updated().is_err());
        std::fs::remove_dir(&path).unwrap();
        assert_eq!(country_of(&file, "192.0.2.1"), Some(country("JP")));

        std::fs::write(&path, fresh).unwrap();
        assert!(file.load_again_if_updated().unwrap());
        assert!(!file.load_again_if_updated().unwrap());
        assert_eq!(country_of(&file, "192.0.2.1"), Some(country("US")));
        assert_eq!(country_of(&file, "198.51.100.1"), Some(country("JP")));
    }

    #[test]
    fn 大きすぎるファイルは_読まずに断る() {
        let dir = temporary_dir();
        let path = dir.path().join("country.mmdb");
        File::create(&path)
            .unwrap()
            .set_len(MAX_FILE_BYTES + 1)
            .unwrap();
        let error = CountryDatabaseFile::load(&path, &[country("JP")]).unwrap_err();
        assert!(matches!(error.reason, LoadFailure::TooLarge), "{error}");
    }

    #[test]
    fn 決めた間隔で更新を見に行き_止める合図ですぐに終わる() {
        let dir = temporary_dir();
        let path = dir.path().join("country.mmdb");
        std::fs::write(&path, country_database(&[("192.0.2.0", 24, "JP")])).unwrap();
        let file = CountryDatabaseFile::load(&path, &[country("JP")]).unwrap();
        std::thread::scope(|scope| {
            let (stop, stopped) = mpsc::channel();
            let file = &file;
            scope.spawn(move || file.keep_up_to_date(Duration::from_millis(5), &stopped));
            let fresh = country_database(&[("192.0.2.0", 25, "US"), ("192.0.2.128", 25, "JP")]);
            std::fs::write(&path, fresh).unwrap();
            let deadline = Instant::now() + PATIENCE;
            while country_of(file, "192.0.2.1") != Some(country("US")) {
                assert!(Instant::now() < deadline, "更新が読み込まれない");
                std::thread::sleep(Duration::from_millis(5));
            }
            drop(stop);
        });

        let (stop, stopped) = mpsc::channel();
        drop(stop);
        let started = Instant::now();
        file.keep_up_to_date(Duration::from_secs(3600), &stopped);
        assert!(started.elapsed() < PATIENCE);
    }
}
