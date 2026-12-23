use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum SegmentError {
    #[error("区分のバイト列ではない")]
    NotASegment,
    #[error("対応していない形式のバージョン {0}")]
    UnsupportedFormat(u32),
    #[error("正規化と語の切り出しの決まりが、作ったときと違う")]
    DifferentTextRules,
    #[error("区分が壊れている（{0}）")]
    Corrupt(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum Error {
    #[error("番号 {first_id} から始まる区分を読めない: {reason}")]
    BrokenSegment { first_id: u64, reason: SegmentError },
    #[error("文書の番号の範囲が、ほかと重なっている")]
    OverlappingSources,
    #[error("1 つの区分に入る文書の数を超えている")]
    TooManyDocuments,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum AddError {
    #[error("文書の番号 {id} が、最後に足した番号 {last} より大きくない")]
    NotNewer { id: u64, last: u64 },
    #[error("メモリの中の索引がいっぱいになっている")]
    Full,
}
