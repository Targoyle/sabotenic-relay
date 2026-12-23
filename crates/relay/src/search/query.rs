use std::collections::{HashSet, VecDeque};
use std::ops::ControlFlow;
use std::sync::Arc;

use sabotenic_proto::{EventView, Filter};
use sabotenic_search::{Error as IndexError, Limits, NormalizedText, Query, Search};
use sabotenic_store::{
    Query as StoreQuery, Record, Snapshot, Store, StoreError, Viewer, Visibility,
};

use super::content_of;
use super::index::{SearchIndex, View};

const STEPS_PER_ADVANCE: usize = 4_000;
const UNITS_PER_ADVANCE: usize = 128;
const CANDIDATES_PER_ADVANCE: usize = 64;
const EVENT_BYTES_PER_UNIT: usize = 64;
const SCAN_BYTES: usize = 4096;
const TERM_BYTES_PER_SEARCH_BYTE: usize = 12;
const RETURNED_EVENT_BYTES: usize = 18;

#[derive(Debug, thiserror::Error)]
pub enum SearchError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("cannot look up the search index: {0}")]
    Index(#[from] IndexError),
}

#[derive(Debug)]
pub struct SearchQuery {
    index: Arc<SearchIndex>,
    scans: VecDeque<Scan>,
    returned: HashSet<u64>,
    viewer: Viewer,
    may_have_withheld: bool,
    now: u64,
    effort: u64,
    memory_estimate: usize,
}

#[derive(Debug)]
struct Scan {
    filter: Filter,
    query: Query,
    search: Search,
    has_more_candidates: bool,
    unchecked: VecDeque<u64>,
    may_check: usize,
    may_return: u64,
}

impl SearchQuery {
    pub fn new(
        index: &Arc<SearchIndex>,
        searches: Vec<Filter>,
        viewer: Viewer,
        now: u64,
        without_terms: &mut Vec<Filter>,
    ) -> Self {
        let mut this = Self {
            index: Arc::clone(index),
            scans: VecDeque::new(),
            returned: HashSet::new(),
            viewer,
            may_have_withheld: false,
            now,
            effort: 0,
            memory_estimate: 0,
        };
        for mut filter in searches {
            let text = filter.search.take().unwrap_or_default();
            let query = Query::parse(&text);
            restrict_to_covered_kinds(&mut filter, index);
            if query.terms().is_empty() {
                without_terms.push(filter);
                continue;
            }
            let may_return = filter.limit.unwrap_or(u64::MAX);
            if filter.is_empty_set() || may_return == 0 {
                continue;
            }
            this.may_have_withheld |= this.viewer.visibility_of(&filter) != Visibility::Full;
            let may_check = index.max_candidates();
            this.memory_estimate = this
                .memory_estimate
                .saturating_add(scan_memory_estimate(&text, may_return, may_check));
            this.scans.push_back(Scan {
                filter,
                search: Search::new(&query),
                query,
                has_more_candidates: true,
                unchecked: VecDeque::new(),
                may_check,
                may_return,
            });
        }
        this
    }

    pub fn most_memory(index: &SearchIndex, filters: &[Filter]) -> usize {
        filters
            .iter()
            .filter_map(|filter| {
                let may_return = filter.limit.unwrap_or(u64::MAX);
                let text = filter.search.as_deref()?;
                Some(scan_memory_estimate(
                    text,
                    may_return,
                    index.max_candidates(),
                ))
            })
            .fold(0, usize::saturating_add)
    }

    pub fn filters(&self) -> impl Iterator<Item = &Filter> {
        self.scans.iter().map(|scan| &scan.filter)
    }

    pub fn is_done(&self) -> bool {
        self.scans.is_empty()
    }

    pub fn effort(&self) -> u64 {
        self.effort
    }

    pub fn may_have_withheld(&self) -> bool {
        self.may_have_withheld
    }

    pub fn memory_estimate(&self) -> usize {
        self.memory_estimate
    }

    pub fn step(
        &mut self,
        store: &Store,
        earlier: &StoreQuery,
        budget: usize,
        mut on_event: impl FnMut(&Record<'_>) -> ControlFlow<()>,
    ) -> Result<(), SearchError> {
        let view = self.index.view();
        let snapshot = store.snapshot()?;
        let mut text = NormalizedText::default();
        let mut left = budget.max(1);
        while left > 0
            && let Some(scan) = self.scans.front_mut()
        {
            let mut cost = 0;
            let (viewer, now) = (&self.viewer, self.now);
            let found = scan.take_step(&view, &snapshot, viewer, now, &mut text, &mut cost);
            left = left.saturating_sub(cost);
            self.effort = self.effort.saturating_add(cost as u64);
            if scan.is_finished() {
                self.scans.pop_front();
            }
            if let Some((serial, record)) = found?
                && !earlier.has_returned(&record)
                && self.returned.insert(serial)
                && on_event(&record).is_break()
            {
                break;
            }
        }
        Ok(())
    }
}

fn scan_memory_estimate(text: &str, may_return: u64, may_check: usize) -> usize {
    let most_returned = usize::try_from(may_return).map_or(may_check, |n| n.min(may_check));
    SCAN_BYTES
        .saturating_add(text.len().saturating_mul(TERM_BYTES_PER_SEARCH_BYTE))
        .saturating_add(most_returned.saturating_mul(RETURNED_EVENT_BYTES))
}

fn restrict_to_covered_kinds(filter: &mut Filter, index: &SearchIndex) {
    match &mut filter.kinds {
        Some(kinds) => kinds.retain(|kind| index.covers(*kind)),
        None => filter.kinds = Some(index.kinds().to_vec()),
    }
}

impl Scan {
    fn is_finished(&self) -> bool {
        let has_candidates = self.has_more_candidates || !self.unchecked.is_empty();
        self.may_return == 0 || self.may_check == 0 || !has_candidates
    }

    fn take_step<'s>(
        &mut self,
        view: &View,
        snapshot: &'s Snapshot<'_>,
        viewer: &Viewer,
        now: u64,
        text: &mut NormalizedText,
        cost: &mut usize,
    ) -> Result<Option<(u64, Record<'s>)>, SearchError> {
        let Some(serial) = self.unchecked.pop_front() else {
            *cost = UNITS_PER_ADVANCE;
            self.find_candidates(view)?;
            return Ok(None);
        };
        *cost = 1;
        let Some(record) = snapshot.record(serial)? else {
            return Ok(None);
        };
        let units_to_read = record.json().len() / EVENT_BYTES_PER_UNIT;
        if !self.filter.tags.is_empty() || viewer.restricts(record.kind()) {
            *cost += units_to_read;
        }
        if !viewer.can_read(&record) {
            return Ok(None);
        }
        self.may_check -= 1;
        if record.is_expired(now) || !record.matches(&self.filter)? {
            return Ok(None);
        }
        *cost += units_to_read;
        match content_of(record.json()) {
            Ok(content) => text.set(&content),
            Err(error) => {
                tracing::warn!(%error, serial, "leaving an event with unreadable content out of the search results");
                return Ok(None);
            }
        }
        if !self.query.matches(text) {
            return Ok(None);
        }
        self.may_return -= 1;
        Ok(Some((serial, record)))
    }

    fn find_candidates(&mut self, view: &View) -> Result<(), IndexError> {
        let limits = Limits {
            steps: STEPS_PER_ADVANCE,
            candidates: CANDIDATES_PER_ADVANCE.min(self.may_check),
        };
        let mut found = Vec::new();
        self.has_more_candidates = false;
        self.has_more_candidates = view.advance(&mut self.search, limits, &mut found)?;
        self.unchecked.extend(found);
        Ok(())
    }
}
