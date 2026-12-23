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
use super::folder::{Folder, FolderError, NewFile, SegmentName};
use super::index::{SearchIndex, SharedMemory, read};
use super::inspection::{Inspection, Inspections};
use super::merge_choice::{Piece, choose_merge};
use super::segment_file::{OpenError, SegmentFile};
use crate::clock::unix_now;
use crate::repeated::RepeatedReports;

const CHECK_FOR_EVENTS_EVERY: Duration = Duration::from_millis(100);
const CHECK_FOR_SYNC_EVERY: Duration = Duration::from_millis(10);
const RETRY_AFTER: Duration = Duration::from_secs(30);
const RECORDS_PER_SNAPSHOT: usize = 500;
const BYTES_PER_SNAPSHOT: usize = 1024 * 1024;
const MERGE_STEPS: usize = 1_000;
const EVENTS_PER_INSPECTION_STEP: usize = 2_000;
const PURGE_BEFORE_REST: Duration = Duration::from_millis(2);
const REST_WHILE_PURGING: Duration = Duration::from_millis(4);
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Copying {
    Memory,
    Merge,
    Purge,
}

#[derive(Debug)]
struct Inspecting {
    name: SegmentName,
    next_ordinal: u32,
    began: Inspection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Inspected {
    Partly,
    AllStored,
    FoundRemoved,
    FoundBroken,
}

#[derive(Debug)]
pub struct Indexer {
    store: Store,
    index: Arc<SearchIndex>,
    folder: Folder,
    options: IndexerOptions,
    stop: Receiver<()>,
    is_stopping: bool,
    not_yet_verified: Vec<SegmentName>,
    tail: Growing,
    full: Option<Growing>,
    missing: VecDeque<Range<u64>>,
    retired_files: Vec<Arc<SegmentFile>>,
    retired_memories: Vec<SharedMemory>,
    inspections: Inspections,
    inspecting: Option<Inspecting>,
    not_removed: Vec<SegmentName>,
    retry_removal_at: Option<Instant>,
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
        on_disk.sort_unstable_by_key(|SegmentName { serials, revision }| {
            (serials.end, u64::MAX - serials.start, *revision)
        });
        let inspections = folder.read_inspections().unwrap_or_else(|error| {
            tracing::warn!(%error, "cannot read when the search index was last inspected; inspecting all of it");
            String::new()
        });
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
            inspections: Inspections::parse(&inspections),
            inspecting: None,
            not_removed: Vec::new(),
            retry_removal_at: None,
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
            let now = unix_now();
            let has_worked = self.do_upkeep(now);
            if is_catching_up && self.missing.is_empty() {
                is_catching_up = false;
                tracing::info!("search index has caught up with the stored events");
            }
            if !has_worked {
                self.purge_some(now);
                self.pause(CHECK_FOR_EVENTS_EVERY);
            }
        }
    }

    pub(super) fn load_segments(&mut self) {
        let mut covered_from = self.tail.serials.start;
        while let Some(name) = self.not_yet_verified.pop() {
            let serials = name.serials.clone();
            self.keep_up();
            if self.is_stopping {
                return;
            }
            if serials.end > covered_from {
                self.remove_file(name);
                continue;
            }
            match self.open_verified(&name) {
                Ok(file) => {
                    self.note_missing(serials.end..covered_from);
                    covered_from = serials.start;
                    self.index.update(|view| view.segments.push(Arc::new(file)));
                }
                Err(error) => {
                    tracing::warn!(%error, ?serials, "cannot use a search index segment; discarding and rebuilding it");
                    self.remove_file(name);
                }
            }
        }
        self.note_missing(FIRST_SERIAL..covered_from);
        let segments = self.index.view().segments.len();
        let ranges_to_build = self.missing.len();
        tracing::info!(segments, ranges_to_build, "opened the search index");
    }

    fn open_verified(&self, name: &SegmentName) -> Result<SegmentFile, OpenError> {
        let file = SegmentFile::open(&self.folder, name.clone())?;
        file.verify()?;
        Ok(file)
    }

    fn remove_file(&mut self, name: SegmentName) {
        match self.folder.remove(&name) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                tracing::warn!(%error, %name, "cannot remove an unused search index segment; retrying later");
                self.not_removed.push(name);
                self.retry_removal_at = Some(Instant::now() + RETRY_AFTER);
            }
            _ => {}
        }
    }

    fn retry_removals(&mut self) {
        if (self.retry_removal_at).is_none_or(|at| Instant::now() < at) {
            return;
        }
        self.retry_removal_at = None;
        for name in std::mem::take(&mut self.not_removed) {
            if !self.is_in_use(&name) {
                self.remove_file(name);
            }
        }
    }

    fn is_in_use(&self, name: &SegmentName) -> bool {
        let view = self.index.view();
        view.segments.iter().any(|file| file.name() == name)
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

    pub(super) fn do_upkeep(&mut self, now: u64) -> bool {
        self.take_out_broken_segments();
        self.remove_retired();
        self.retry_removals();
        self.unless_retrying_later(|indexer| indexer.next_upkeep(now))
    }

    pub(super) fn purge_some(&mut self, now: u64) -> bool {
        self.unless_retrying_later(|indexer| indexer.next_purge(now))
    }

    fn unless_retrying_later(
        &mut self,
        work: impl FnOnce(&mut Self) -> Result<bool, UpkeepError>,
    ) -> bool {
        if self.retry_at.is_some_and(|at| Instant::now() < at) {
            return false;
        }
        self.retry_at = None;
        work(self).unwrap_or_else(|error| {
            tracing::error!(%error, "cannot write the search index; retrying later");
            self.retry_at = Some(Instant::now() + RETRY_AFTER);
            false
        })
    }

    #[cfg(test)]
    pub(super) fn retry_now(&mut self) {
        self.retry_at = None;
        self.retry_removal_at = (self.retry_removal_at).map(|_| Instant::now());
    }

    #[cfg(test)]
    pub(super) fn retired_memories(&self) -> usize {
        self.retired_memories.len()
    }

    fn next_upkeep(&mut self, now: u64) -> Result<bool, UpkeepError> {
        if let Some(full) = self.full.clone() {
            self.write_full(&full, now)?;
        } else if self.retired_files.is_empty() && !self.missing.is_empty() {
            self.build_newest_missing(now)?;
        } else if let Some(group) = self.group_to_merge() {
            self.merge(&group, Copying::Merge, now)?;
        } else if self.inspections.has_unsaved() {
            self.save_inspections()?;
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
            let name = file.name().clone();
            match Arc::try_unwrap(file) {
                Ok(file) => {
                    drop(file);
                    self.remove_file(name);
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

    fn next_purge(&mut self, now: u64) -> Result<bool, UpkeepError> {
        if !self.retired_files.is_empty() {
            return Ok(false);
        }
        if self.inspecting.is_none() {
            self.inspecting = self.begin_inspection(now)?;
        }
        let Some(mut inspecting) = self.inspecting.take() else {
            return Ok(false);
        };
        let view = self.index.view();
        let found = (view.segments.iter()).find(|file| *file.name() == inspecting.name);
        let Some(file) = found.cloned() else {
            return Ok(true);
        };
        drop(view);
        match self.inspect_some(&file, &mut inspecting)? {
            Inspected::Partly => self.inspecting = Some(inspecting),
            Inspected::AllStored => self.inspections.record(inspecting.name, inspecting.began),
            Inspected::FoundRemoved => self.merge(&[file], Copying::Purge, now)?,
            Inspected::FoundBroken => {}
        }
        Ok(true)
    }

    fn begin_inspection(&mut self, now: u64) -> Result<Option<Inspecting>, StoreError> {
        let view = self.index.view();
        let mut due: Vec<&SegmentName> = (view.segments.iter())
            .map(|file| file.name())
            .filter(|name| self.inspections.is_due(name, now))
            .collect();
        if due.is_empty() {
            return Ok(None);
        }
        let began = self.inspection_at(now)?;
        due.retain(|name| !self.inspections.skip_if_nothing_was_removed(name, began));
        let longest_ago = (due.into_iter()).min_by_key(|name| self.inspections.last_began_at(name));
        Ok(longest_ago.map(|name| Inspecting {
            name: name.clone(),
            next_ordinal: 0,
            began,
        }))
    }

    fn inspection_at(&self, now: u64) -> Result<Inspection, StoreError> {
        Ok(Inspection {
            began_at: now,
            removed_so_far: self.store.snapshot()?.removed_so_far()?,
        })
    }

    fn inspect_some(
        &self,
        file: &SegmentFile,
        inspecting: &mut Inspecting,
    ) -> Result<Inspected, StoreError> {
        let segment = match file.segment() {
            Ok(segment) => segment,
            Err(reason) => {
                file.mark_broken(reason);
                return Ok(Inspected::FoundBroken);
            }
        };
        let snapshot = self.store.snapshot()?;
        for _ in 0..EVENTS_PER_INSPECTION_STEP {
            if inspecting.next_ordinal as usize >= segment.len() {
                return Ok(Inspected::AllStored);
            }
            let Some(serial) = segment.id(inspecting.next_ordinal) else {
                file.mark_broken(SegmentError::Corrupt("document id"));
                return Ok(Inspected::FoundBroken);
            };
            if !snapshot.contains(serial)? {
                return Ok(Inspected::FoundRemoved);
            }
            inspecting.next_ordinal += 1;
        }
        Ok(Inspected::Partly)
    }

    fn save_inspections(&mut self) -> Result<(), UpkeepError> {
        let view = self.index.view();
        self.inspections
            .keep_only(|name| view.segments.iter().any(|file| file.name() == name));
        drop(view);
        let mut file = self.folder.create_inspections()?;
        if let Err(error) = file.write(self.inspections.to_text().as_bytes()) {
            file.discard();
            return Err(error.into());
        }
        self.finish(file)?;
        self.inspections.mark_saved();
        Ok(())
    }

    fn write_full(&mut self, full: &Growing, now: u64) -> Result<(), UpkeepError> {
        let began = self.inspection_at(now)?;
        let name = SegmentName::first(full.serials.clone());
        let bytes = read(&full.memory).to_segment();
        let segment = Segment::open(&bytes).map_err(OpenError::from)?;
        let mut file = self.folder.create_segment(&name)?;
        match self.write_stored(&[segment], Copying::Memory, now, &mut file) {
            Ok(true) => {}
            Ok(false) => {
                file.discard();
                return Ok(());
            }
            Err(error) => {
                file.discard();
                return Err(error);
            }
        }
        drop(bytes);
        self.finish(file)?;
        let written = SegmentFile::open(&self.folder, name.clone())?;
        self.inspections.record(name, began);
        self.index.update(|view| {
            view.memories
                .retain(|memory| !Arc::ptr_eq(memory, &full.memory));
            view.segments.push(Arc::new(written));
        });
        self.full = None;
        self.retired_memories.push(Arc::clone(&full.memory));
        Ok(())
    }

    fn write_built(&mut self, built: &Growing) -> Result<SegmentFile, UpkeepError> {
        let name = SegmentName::first(built.serials.clone());
        let bytes = read(&built.memory).to_segment();
        let mut file = self.folder.create_segment(&name)?;
        if let Err(error) = file.write(&bytes) {
            file.discard();
            return Err(error.into());
        }
        drop(bytes);
        self.finish(file)?;
        Ok(SegmentFile::open(&self.folder, name)?)
    }

    fn finish(&mut self, file: NewFile) -> Result<(), UpkeepError> {
        let store = (self.options.sync_store_first).then(|| self.store.clone());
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
        syncing.join().unwrap_or(Err(UpkeepError::SyncStopped))
    }

    fn build_newest_missing(&mut self, now: u64) -> Result<(), UpkeepError> {
        let Some(range) = self.missing.front().cloned() else {
            return Ok(());
        };
        let newest = range
            .end
            .saturating_sub(self.options.serials_per_segment)
            .max(range.start);
        let began = self.inspection_at(now)?;
        let mut growing = Growing::starting_at(newest);
        while self.index_some(&mut growing, Some(range.end))? == Reading::Paused
            && !growing.is_full(&self.options)
        {
            self.keep_up();
            if self.is_stopping {
                return Ok(());
            }
        }
        let built = self.write_built(&growing)?;
        self.inspections.record(built.name().clone(), began);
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

    fn merge(
        &mut self,
        group: &[Arc<SegmentFile>],
        copying: Copying,
        now: u64,
    ) -> Result<(), UpkeepError> {
        let name = match group {
            [] => return Ok(()),
            [only] => only.name().next_revision(),
            [oldest, .., newest] => {
                SegmentName::first(oldest.serials().start..newest.serials().end)
            }
        };
        let began = self.inspection_at(now)?;
        let mut file = self.folder.create_segment(&name)?;
        match self.write_merged(group, copying, now, &mut file) {
            Ok(true) => self.finish(file)?,
            Ok(false) => {
                file.discard();
                return Ok(());
            }
            Err(error) => {
                file.discard();
                return Err(error);
            }
        }
        let merged = SegmentFile::open(&self.folder, name.clone())?;
        if group.iter().any(|file| file.is_broken()) {
            drop(merged);
            self.remove_file(name);
            return Ok(());
        }
        if copying == Copying::Purge {
            tracing::info!(%name, "rewrote a search index segment to leave out removed events");
        }
        self.inspections.record(name, began);
        self.replace_in_view(group, Some(merged));
        Ok(())
    }

    fn write_merged(
        &mut self,
        group: &[Arc<SegmentFile>],
        copying: Copying,
        now: u64,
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
        match self.write_stored(&segments, copying, now, file) {
            Err(UpkeepError::Search(SearchError::BrokenSegment { first_id, reason })) => {
                mark_broken(group, first_id, reason);
                Ok(false)
            }
            result => result,
        }
    }

    fn write_stored(
        &mut self,
        segments: &[Segment<'_>],
        copying: Copying,
        now: u64,
        file: &mut NewFile,
    ) -> Result<bool, UpkeepError> {
        let store = self.store.clone();
        let mut merger = Merger::new(segments)?;
        let mut out = Vec::new();
        let mut resumed_at = Instant::now();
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
            let has_more = advanced?;
            file.write(&out)?;
            out.clear();
            if !has_more {
                return Ok(true);
            }
            self.keep_up();
            if copying != Copying::Memory
                && let Some(full) = self.full.clone()
            {
                self.write_full(&full, now)?;
            }
            if copying == Copying::Purge && resumed_at.elapsed() >= PURGE_BEFORE_REST {
                self.pause(REST_WHILE_PURGING);
                resumed_at = Instant::now();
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
