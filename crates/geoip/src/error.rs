#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DatabaseError {
    #[error("MMDB 形式のメタデータが見つからない")]
    MissingMetadata,
    #[error("メタデータの {0} が、無いか、重なっているか、数でない")]
    MetadataValue(&'static str),
    #[error("対応していない形式のバージョン: {0}")]
    FormatVersion(u64),
    #[error("対応していないレコードの大きさ: {0} ビット")]
    RecordSize(u64),
    #[error("対応していない IP のバージョン: {0}")]
    IpVersion(u64),
    #[error("探索木が、メタデータの示す大きさに足りない")]
    TreeTooShort,
    #[error("探索木とデータの間の区切りが無い")]
    MissingSeparator,
    #[error("探索木が、データの範囲の外を指している")]
    RecordOutOfRange,
    #[error("アドレスの最後のビットまでたどっても、探索木が終わらない")]
    TreeTooDeep,
    #[error("データの項目が、範囲の外にある")]
    FieldOutOfRange,
    #[error("データの項目の型か大きさが、形式に合わない")]
    MalformedField,
    #[error("ポインターが、別のポインターを指している")]
    PointerToPointer,
    #[error("国の情報が、決まった型で入っていない")]
    UnexpectedType,
    #[error("データを読む手間が上限を超えた")]
    TooMuchWork,
}
