#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum StoreError {
    #[error("file operation failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("LMDB error: {0}")]
    Lmdb(heed::Error),
    #[error("database has reached the map size limit")]
    MapFull,
    #[error("schema version does not match (file: {found}, this program: {expected})")]
    SchemaVersion { found: u32, expected: u32 },
    #[error("database is corrupt: {0}")]
    Corrupt(&'static str),
    #[error("event is too large to store")]
    TooLarge,
    #[error("another process has the database open for writing")]
    InUse,
    #[error("there is no database in the directory")]
    NotFound,
    #[error(
        "database does not have the table `{0}`; start the relay of this version once to add it"
    )]
    MissingTable(&'static str),
    #[error("event is not a request to vanish")]
    NotVanishRequest,
    #[error("an event that must be stored together with another one was not stored")]
    Incomplete,
}

impl From<heed::Error> for StoreError {
    fn from(error: heed::Error) -> Self {
        match error {
            heed::Error::Mdb(heed::MdbError::MapFull) => Self::MapFull,
            heed::Error::Io(error) => Self::Io(error),
            other => Self::Lmdb(other),
        }
    }
}
