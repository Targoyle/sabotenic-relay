use std::sync::{Arc, PoisonError, RwLock, RwLockReadGuard};

use sabotenic_search::{Error, Limits, MemoryIndex, Search, Segment, Source};

use super::segment_file::SegmentFile;

pub type SharedMemory = Arc<RwLock<MemoryIndex>>;

#[derive(Debug)]
pub struct SearchIndex {
    kinds: Vec<u16>,
    max_candidates: usize,
    view: RwLock<Arc<View>>,
}

#[derive(Debug, Clone, Default)]
pub struct View {
    pub segments: Vec<Arc<SegmentFile>>,
    pub memories: Vec<SharedMemory>,
}

impl SearchIndex {
    pub fn new(mut kinds: Vec<u16>, max_candidates: usize) -> Self {
        kinds.sort_unstable();
        kinds.dedup();
        Self {
            kinds,
            max_candidates,
            view: RwLock::default(),
        }
    }

    pub fn kinds(&self) -> &[u16] {
        &self.kinds
    }

    pub fn covers(&self, kind: u16) -> bool {
        self.kinds.binary_search(&kind).is_ok()
    }

    pub fn max_candidates(&self) -> usize {
        self.max_candidates
    }

    pub fn view(&self) -> Arc<View> {
        Arc::clone(&self.view.read().unwrap_or_else(PoisonError::into_inner))
    }

    pub fn update(&self, change: impl FnOnce(&mut View)) {
        let mut view = View::clone(&self.view());
        change(&mut view);
        view.segments
            .sort_unstable_by_key(|file| file.serials().start);
        let fresh = Arc::new(view);
        let replaced = {
            let mut current = self.view.write().unwrap_or_else(PoisonError::into_inner);
            std::mem::replace(&mut *current, fresh)
        };
        drop(replaced);
    }
}

pub fn read(memory: &SharedMemory) -> RwLockReadGuard<'_, MemoryIndex> {
    memory.read().unwrap_or_else(PoisonError::into_inner)
}

impl View {
    pub fn advance(
        &self,
        search: &mut Search,
        limits: Limits,
        candidates: &mut Vec<u64>,
    ) -> Result<bool, Error> {
        loop {
            let segments: Vec<Segment<'_>> = (self.segments.iter())
                .filter(|file| !file.is_broken())
                .filter_map(|file| {
                    file.segment()
                        .map_err(|reason| file.mark_broken(reason))
                        .ok()
                })
                .collect();
            let memories: Vec<_> = self.memories.iter().map(read).collect();
            let sources: Vec<Source<'_>> = segments
                .into_iter()
                .map(Source::Segment)
                .chain(memories.iter().map(|memory| Source::Memory(memory)))
                .collect();
            match search.advance(&sources, limits, candidates) {
                Err(Error::BrokenSegment { first_id, reason }) => {
                    let broken = self
                        .segments
                        .iter()
                        .find(|file| !file.is_broken() && file.serials().contains(&first_id));
                    let Some(broken) = broken else {
                        return Err(Error::BrokenSegment { first_id, reason });
                    };
                    broken.mark_broken(reason);
                }
                result => return result,
            }
        }
    }
}
