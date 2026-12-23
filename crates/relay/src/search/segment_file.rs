use std::fs::File;
use std::io;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};

use memmap2::Mmap;
use sabotenic_search::{Segment, SegmentError};

use super::folder::{Folder, SegmentName};

#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Segment(#[from] SegmentError),
    #[error("contains serials outside the range in the file name")]
    OutOfRange,
}

#[derive(Debug)]
pub struct SegmentFile {
    name: SegmentName,
    bytes: Mmap,
    is_broken: AtomicBool,
}

impl SegmentFile {
    pub fn open(folder: &Folder, name: SegmentName) -> Result<Self, OpenError> {
        let bytes = map_finished_file(&File::open(folder.path_of(&name))?)?;
        let segment = Segment::open(&bytes)?;
        let ids = [segment.first_id(), segment.last_id()];
        if !ids.iter().flatten().all(|id| name.serials.contains(id)) {
            return Err(OpenError::OutOfRange);
        }
        Ok(Self {
            name,
            bytes,
            is_broken: AtomicBool::new(false),
        })
    }

    pub fn verify(&self) -> Result<(), SegmentError> {
        self.segment()?.verify()
    }

    pub fn name(&self) -> &SegmentName {
        &self.name
    }

    pub fn serials(&self) -> &Range<u64> {
        &self.name.serials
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
            let serials = self.serials();
            tracing::error!(%reason, ?serials, "search index segment is corrupt; removing and rebuilding it");
        }
    }
}

#[allow(unsafe_code)]
fn map_finished_file(file: &File) -> io::Result<Mmap> {
    unsafe { Mmap::map(file) }
}
