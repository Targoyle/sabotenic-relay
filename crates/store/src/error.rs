#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum StoreError {
    #[error("ファイルの操作に失敗した: {0}")]
    Io(#[from] std::io::Error),
    #[error("LMDB のエラー: {0}")]
    Lmdb(heed::Error),
    #[error("データベースがマップの大きさの上限に達した")]
    MapFull,
    #[error("スキーマのバージョンが違う（ファイルは {found}、このプログラムは {expected}）")]
    SchemaVersion { found: u32, expected: u32 },
    #[error("データベースの内容が壊れている: {0}")]
    Corrupt(&'static str),
    #[error("イベントが大きすぎて保存できない")]
    TooLarge,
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
