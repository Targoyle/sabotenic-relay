use std::collections::VecDeque;
use std::io;
use std::ops::Range;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, PoisonError};
use std::time::Duration;

use sabotenic_proto::EventView;
use sabotenic_search::{Error as SearchError, Merger, NormalizedText, Segment, SegmentError};
use sabotenic_store::{Store, StoreError};
use tokio::time::Instant;

use super::content_of;
use super::folder::{Folder, FolderError, NewFile};
use super::index::{SearchIndex, SharedMemory, read};
use super::merge_choice::{Piece, choose_merge};
use super::segment_file::{OpenError, SegmentFile};
use crate::repeated::RepeatedReports;

const CHECK_FOR_EVENTS_EVERY: Duration = Duration::from_millis(100);
const CHECK_FOR_SYNC_EVERY: Duration = Duration::from_millis(10);
const RETRY_AFTER: Duration = Duration::from_secs(30);
const RECORDS_PER_SNAPSHOT: usize = 500;
const BYTES_PER_SNAPSHOT: usize = 1024 * 1024;
const MERGE_STEPS: usize = 1_000;
const FIRST_SERIAL: u64 = 1;

#[derive(Debug, thiserror::Error)]
pub enum IndexerError {
    #[error(transparent)]
    Folder(#[from] FolderError),
    #[error("cannot read the state of the store to build the search index: {0}")]
    Store(#[from] StoreError),
}

#[derive(Debug, thiserror::Error)]
enum UpkeepError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Open(#[from] OpenError),
    #[error(transparent)]
    Search(#[from] SearchError),
    #[error("stopped in the middle of a disk sync")]
    SyncStopped,
}

#[derive(Debug, Clone, Copy)]
pub struct IndexerOptions {
    pub memory_bytes: usize,
    pub serials_per_segment: u64,
    pub sync_store_first: bool,
}

#[derive(Debug, Clone)]
pub(super) struct Growing {
    pub(super) serials: Range<u64>,
    memory: SharedMemory,
    memory_usage: usize,
}

impl Growing {
    pub(super) fn starting_at(serial: u64) -> Self {
        Self {
            serials: serial..serial,
            memory: SharedMemory::default(),
            memory_usage: 0,
        }
    }

    fn is_full(&self, options: &IndexerOptions) -> bool {
        self.memory_usage >= options.memory_bytes
            || self.serials.end - self.serials.start >= options.serials_per_segment
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Reading {
    Paused,
    ReachedEnd,
}

#[derive(Debug)]
pub struct Indexer {
    store: Store,
    index: Arc<SearchIndex>,
    folder: Folder,
    options: IndexerOptions,
    stop: Receiver<()>,
    is_stopping: bool,
    not_yet_verified: Vec<Range<u64>>,
    tail: Growing,
    full: Option<Growing>,
    missing: VecDeque<Range<u64>>,
    retired_files: Vec<Arc<SegmentFile>>,
    retired_memories: Vec<SharedMemory>,
    retry_at: Option<Instant>,
    text: NormalizedText,
    failures: RepeatedReports<()>,
}

impl Indexer {
    pub fn new(
        store: Store,
        index: Arc<SearchIndex>,
        folder: Folder,
        options: IndexerOptions,
        stop: Receiver<()>,
    ) -> Result<Self, IndexerError> {
        let next_serial = store.snapshot()?.next_serial()?;
        let mut on_disk = folder.segments().map_err(|source| FolderError::Io {
            path: folder.path().to_owned(),
            source,
        })?;
        on_disk.sort_unstable_by_key(|serials| (serials.end, u64::MAX - serials.start));
        let tail = Growing::starting_at(next_serial);
        index.update(|view| view.memories.push(Arc::clone(&tail.memory)));
        Ok(Self {
            store,
            index,
            folder,
            options,
            stop,
            is_stopping: false,
            not_yet_verified: on_disk,
            tail,
            full: None,
            missing: VecDeque::new(),
            retired_files: Vec::new(),
            retired_memories: Vec::new(),
            retry_at: None,
            text: NormalizedText::default(),
            failures: RepeatedReports::default(),
        })
    }

    pub fn run(mut self) {
        self.load_segments();
        let mut is_catching_up = !self.missing.is_empty();
        while !self.is_stopping {
            self.keep_up();
            let has_worked = self.do_upkeep();
            if is_catching_up && self.missing.is_empty() {
                is_catching_up = false;
                tracing::info!("search index has caught up with the stored events");
            }
            if !has_worked {
                self.pause(CHECK_FOR_EVENTS_EVERY);
            }
        }
    }

    pub(super) fn load_segments(&mut self) {
        let mut covered_from = self.tail.serials.start;
        while let Some(serials) = self.not_yet_verified.pop() {
            self.keep_up();
            if self.is_stopping {
                return;
            }
            if serials.end > covered_from {
                self.remove_file(&serials);
                continue;
            }
            match self.open_verified(&serials) {
                Ok(file) => {
                    self.note_missing(serials.end..covered_from);
                    covered_from = serials.start;
                    self.index.update(|view| view.segments.push(Arc::new(file)));
                }
                Err(error) => {
                    tracing::warn!(%error, ?serials, "cannot use a search index segment; discarding and rebuilding it");
                    self.remove_file(&serials);
                }
            }
        }
        self.note_missing(FIRST_SERIAL..covered_from);
        let segments = self.index.view().segments.len();
        let ranges_to_build = self.missing.len();
        tracing::info!(segments, ranges_to_build, "opened the search index");
    }

    fn open_verified(&self, serials: &Range<u64>) -> Result<SegmentFile, OpenError> {
        let file = SegmentFile::open(&self.folder.path_of(serials), serials.clone())?;
        file.verify()?;
        Ok(file)
    }

    fn remove_file(&self, serials: &Range<u64>) {
        if let Err(error) = self.folder.remove(serials) {
            tracing::warn!(%error, ?serials, "cannot remove an unused search index segment");
        }
    }

    fn note_missing(&mut self, serials: Range<u64>) {
        if serials.start < serials.end {
            self.missing.push_back(serials);
        }
    }

    fn pause(&mut self, at_most: Duration) {
        if self.stop.recv_timeout(at_most) != Err(RecvTimeoutError::Timeout) {
            self.is_stopping = true;
        }
    }

    pub(super) fn keep_up(&mut self) {
        loop {
            self.pause(Duration::ZERO);
            if self.is_stopping || (self.tail.is_full(&self.options) && !self.start_new_tail()) {
                return;
            }
            let mut tail = self.tail.clone();
            let result = self.index_some(&mut tail, None);
            self.tail = tail;
            match result {
                Ok(Reading::Paused) => {}
                Ok(Reading::ReachedEnd) => {
                    if self.tail.is_full(&self.options) {
                        self.start_new_tail();
                    }
                    return;
                }
                Err(error) => {
                    if let Some(unreported) = self.failures.due((), Instant::now()) {
                        tracing::error!(%error, unreported, "cannot read events to add to the search index");
                    }
                    return;
                }
            }
        }
    }

    fn start_new_tail(&mut self) -> bool {
        if self.full.is_some() {
            return false;
        }
        let fresh = Growing::starting_at(self.tail.serials.end);
        self.index
            .update(|view| view.memories.push(Arc::clone(&fresh.memory)));
        self.full = Some(std::mem::replace(&mut self.tail, fresh));
        true
    }

    pub(super) fn index_some(
        &mut self,
        growing: &mut Growing,
        end: Option<u64>,
    ) -> Result<Reading, StoreError> {
        let store = self.store.clone();
        let snapshot = store.snapshot()?;
        let end = match end {
            Some(end) => end,
            None => snapshot.next_serial()?,
        };
        let serials = snapshot.serials(growing.serials.end..end)?;
        let mut bytes_read = 0;
        for (records_read, serial) in serials.enumerate() {
            let serial = serial?;
            if records_read == RECORDS_PER_SNAPSHOT
                || bytes_read >= BYTES_PER_SNAPSHOT
                || growing.is_full(&self.options)
            {
                return Ok(Reading::Paused);
            }
            match snapshot.record(serial) {
                Ok(Some(record)) if self.index.covers(record.kind()) => {
                    bytes_read += record.json().len();
                    self.add(growing, serial, record.json());
                }
                Ok(_) => {}
                Err(StoreError::Corrupt(reason)) => {
                    tracing::warn!(
                        reason,
                        serial,
                        "leaving a corrupt record out of the search index"
                    );
                }
                Err(error) => return Err(error),
            }
            growing.serials.end = serial.saturating_add(1);
        }
        growing.serials.end = growing.serials.end.max(end);
        Ok(Reading::ReachedEnd)
    }

    fn add(&mut self, growing: &mut Growing, serial: u64, event_json: &[u8]) {
        match content_of(event_json) {
            Ok(content) => self.text.set(&content),
            Err(error) => {
                tracing::warn!(%error, serial, "leaving an event with unreadable content out of the search index");
                return;
            }
        }
        let mut memory = growing
            .memory
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if let Err(error) = memory.add(serial, &self.text) {
            tracing::error!(%error, serial, "cannot add an event to the search index");
        }
        growing.memory_usage = memory.memory_usage();
    }

    pub(super) fn do_upkeep(&mut self) -> bool {
        self.take_out_broken_segments();
        self.remove_retired();
        if self.retry_at.is_some_and(|at| Instant::now() < at) {
            return false;
        }
        self.retry_at = None;
        self.next_upkeep().unwrap_or_else(|error| {
            tracing::error!(%error, "cannot write the search index; retrying later");
            self.retry_at = Some(Instant::now() + RETRY_AFTER);
            false
        })
    }

    #[cfg(test)]
    pub(super) fn retry_now(&mut self) {
        self.retry_at = None;
    }

    #[cfg(test)]
    pub(super) fn retired_memories(&self) -> usize {
        self.retired_memories.len()
    }

    fn next_upkeep(&mut self) -> Result<bool, UpkeepError> {
        if let Some(full) = self.full.clone() {
            self.write_full(&full)?;
        } else if self.retired_files.is_empty() && !self.missing.is_empty() {
            self.build_newest_missing()?;
        } else if let Some(group) = self.group_to_merge() {
            self.merge(&group)?;
        } else {
            return Ok(false);
        }
        Ok(true)
    }

    fn release_retired_memories(&mut self) {
        self.retired_memories
            .retain(|memory| Arc::strong_count(memory) > 1);
    }

    fn remove_retired(&mut self) {
        self.release_retired_memories();
        for file in std::mem::take(&mut self.retired_files) {
            let serials = file.serials().clone();
            match Arc::try_unwrap(file) {
                Ok(file) => {
                    drop(file);
                    self.remove_file(&serials);
                }
                Err(in_use) => self.retired_files.push(in_use),
            }
        }
    }

    fn take_out_broken_segments(&mut self) {
        let view = self.index.view();
        let broken = view.segments.iter().filter(|file| file.is_broken());
        for file in broken {
            self.missing.push_front(file.serials().clone());
            self.replace_in_view(std::slice::from_ref(file), None);
        }
    }

    fn replace_in_view(&mut self, old: &[Arc<SegmentFile>], new: Option<SegmentFile>) {
        let is_old = |file: &Arc<SegmentFile>| old.iter().any(|old| Arc::ptr_eq(old, file));
        self.index.update(|view| {
            view.segments.retain(|file| !is_old(file));
            view.segments.extend(new.map(Arc::new));
        });
        self.retired_files.extend(old.iter().cloned());
    }

    fn write_full(&mut self, full: &Growing) -> Result<(), UpkeepError> {
        let written = self.write_memory(full)?;
        self.index.update(|view| {
            view.memories
                .retain(|memory| !Arc::ptr_eq(memory, &full.memory));
            view.segments.push(Arc::new(written));
        });
        self.full = None;
        self.retired_memories.push(Arc::clone(&full.memory));
        Ok(())
    }

    fn write_memory(&mut self, growing: &Growing) -> Result<SegmentFile, UpkeepError> {
        let bytes = read(&growing.memory).to_segment();
        let mut file = self.folder.create_segment(&growing.serials)?;
        if let Err(error) = file.write(&bytes) {
            file.discard();
            return Err(error.into());
        }
        drop(bytes);
        self.finish(file, &growing.serials, self.options.sync_store_first)
    }

    fn finish(
        &mut self,
        file: NewFile,
        serials: &Range<u64>,
        sync_store_first: bool,
    ) -> Result<SegmentFile, UpkeepError> {
        let store = sync_store_first.then(|| self.store.clone());
        let syncing = std::thread::Builder::new()
            .name("search-sync".to_owned())
            .spawn(move || -> Result<(), UpkeepError> {
                if let Some(store) = store {
                    store.sync()?;
                }
                Ok(file.finish()?)
            })?;
        while !syncing.is_finished() && !self.is_stopping {
            self.keep_up();
            self.pause(CHECK_FOR_SYNC_EVERY);
        }
        syncing.join().unwrap_or(Err(UpkeepError::SyncStopped))?;
        Ok(SegmentFile::open(
            &self.folder.path_of(serials),
            serials.clone(),
        )?)
    }

    fn build_newest_missing(&mut self) -> Result<(), UpkeepError> {
        let Some(range) = self.missing.front().cloned() else {
            return Ok(());
        };
        let newest = range
            .end
            .saturating_sub(self.options.serials_per_segment)
            .max(range.start);
        let mut growing = Growing::starting_at(newest);
        while self.index_some(&mut growing, Some(range.end))? == Reading::Paused
            && !growing.is_full(&self.options)
        {
            self.keep_up();
            if self.is_stopping {
                return Ok(());
            }
        }
        let built = self.write_memory(&growing)?;
        self.index
            .update(|view| view.segments.push(Arc::new(built)));
        self.missing.pop_front();
        for left in [range.start..newest, growing.serials.end..range.end] {
            if left.start < left.end {
                self.missing.push_front(left);
            }
        }
        Ok(())
    }

    fn group_to_merge(&self) -> Option<Vec<Arc<SegmentFile>>> {
        let segments = &self.index.view().segments;
        let pieces: Vec<Piece> = segments
            .iter()
            .map(|file| Piece {
                serials: file.serials().clone(),
                bytes: file.len_in_bytes(),
            })
            .collect();
        let smallest_tier_bytes = u64::try_from(self.options.memory_bytes).unwrap_or(u64::MAX);
        let chosen = choose_merge(&pieces, smallest_tier_bytes)?;
        segments.get(chosen).map(<[_]>::to_vec)
    }

    fn merge(&mut self, group: &[Arc<SegmentFile>]) -> Result<(), UpkeepError> {
        let (Some(oldest), Some(newest)) = (group.first(), group.last()) else {
            return Ok(());
        };
        let serials = oldest.serials().start..newest.serials().end;
        let mut file = self.folder.create_segment(&serials)?;
        let merged = match self.write_merged(group, &mut file) {
            Ok(true) => self.finish(file, &serials, false)?,
            Ok(false) => {
                file.discard();
                return Ok(());
            }
            Err(error) => {
                file.discard();
                return Err(error);
            }
        };
        if group.iter().any(|file| file.is_broken()) {
            drop(merged);
            self.remove_file(&serials);
            return Ok(());
        }
        self.replace_in_view(group, Some(merged));
        Ok(())
    }

    fn write_merged(
        &mut self,
        group: &[Arc<SegmentFile>],
        file: &mut NewFile,
    ) -> Result<bool, UpkeepError> {
        let mut segments: Vec<Segment<'_>> = Vec::with_capacity(group.len());
        for input in group {
            match input.segment() {
                Ok(segment) => segments.push(segment),
                Err(reason) => {
                    input.mark_broken(reason);
                    return Ok(false);
                }
            }
        }
        let store = self.store.clone();
        let mut merger = Merger::new(&segments)?;
        let mut out = Vec::new();
        loop {
            let snapshot = store.snapshot()?;
            let mut failure = None;
            let is_kept = |serial| {
                snapshot.contains(serial).unwrap_or_else(|error| {
                    failure = Some(error);
                    true
                })
            };
            let advanced = merger.advance(MERGE_STEPS, is_kept, &mut out);
            drop(snapshot);
            if let Some(error) = failure {
                return Err(error.into());
            }
            let has_more = match advanced {
                Ok(has_more) => has_more,
                Err(SearchError::BrokenSegment { first_id, reason }) => {
                    mark_broken(group, first_id, reason);
                    return Ok(false);
                }
                Err(error) => return Err(error.into()),
            };
            file.write(&out)?;
            out.clear();
            if !has_more {
                return Ok(true);
            }
            self.keep_up();
            if let Some(full) = self.full.clone() {
                self.write_full(&full)?;
            }
            self.release_retired_memories();
            if self.is_stopping {
                return Ok(false);
            }
        }
    }
}

fn mark_broken(group: &[Arc<SegmentFile>], first_id: u64, reason: SegmentError) {
    group
        .iter()
        .filter(|file| file.serials().contains(&first_id))
        .for_each(|file| file.mark_broken(reason));
}
