use std::fs::File;
use std::io;
use std::ops::Range;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use memmap2::Mmap;
use sabotenic_search::{Segment, SegmentError};

#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Segment(#[from] SegmentError),
    #[error("ファイルの名前が表す範囲の外の番号が入っている")]
    OutOfRange,
}

#[derive(Debug)]
pub struct SegmentFile {
    serials: Range<u64>,
    bytes: Mmap,
    is_broken: AtomicBool,
}

impl SegmentFile {
    pub fn open(path: &Path, serials: Range<u64>) -> Result<Self, OpenError> {
        let bytes = map_finished_file(&File::open(path)?)?;
        let segment = Segment::open(&bytes)?;
        let ids = [segment.first_id(), segment.last_id()];
        if !ids.iter().flatten().all(|id| serials.contains(id)) {
            return Err(OpenError::OutOfRange);
        }
        Ok(Self {
            serials,
            bytes,
            is_broken: AtomicBool::new(false),
        })
    }

    pub fn verify(&self) -> Result<(), SegmentError> {
        self.segment()?.verify()
    }

    pub fn serials(&self) -> &Range<u64> {
        &self.serials
    }

    pub fn segment(&self) -> Result<Segment<'_>, SegmentError> {
        Segment::open(&self.bytes)
    }

    pub fn len_in_bytes(&self) -> u64 {
        u64::try_from(self.bytes.len()).unwrap_or(u64::MAX)
    }

    pub fn is_broken(&self) -> bool {
        self.is_broken.load(Ordering::Relaxed)
    }

    pub fn mark_broken(&self, reason: SegmentError) {
        if !self.is_broken.swap(true, Ordering::Relaxed) {
            let serials = &self.serials;
            tracing::error!(%reason, ?serials, "検索の索引の区分が壊れているので、除いて作り直す");
        }
    }
}

#[allow(unsafe_code)]
fn map_finished_file(file: &File) -> io::Result<Mmap> {
    unsafe { Mmap::map(file) }
}
