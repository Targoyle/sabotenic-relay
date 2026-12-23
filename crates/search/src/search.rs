use std::cmp::Reverse;

use crate::{
    block::Block,
    error::{Error, SegmentError},
    grams::Gram,
    memory::{MemoryIndex, MemoryList},
    query::Query,
    segment::{Segment, SegmentList},
    steps::Steps,
};

const STEPS_PER_LOOKUP: usize = 32;
const STEPS_PER_BLOCK: usize = 48;

#[derive(Debug, Clone, Copy)]
pub enum Source<'a> {
    Memory(&'a MemoryIndex),
    Segment(Segment<'a>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub steps: usize,
    pub candidates: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Search {
    grams: Vec<Gram>,
    up_to: Option<u64>,
}

enum Stop {
    Paused,
    Exhausted,
}

struct Budget {
    steps: Steps,
    candidates: usize,
}

impl Budget {
    fn is_spent(&self) -> bool {
        !self.steps.are_left() || self.candidates == 0
    }
}

impl Search {
    pub fn new(query: &Query) -> Self {
        Self {
            grams: query.grams(),
            up_to: Some(u64::MAX),
        }
    }

    pub fn advance(
        &mut self,
        sources: &[Source<'_>],
        limits: Limits,
        out: &mut Vec<u64>,
    ) -> Result<bool, Error> {
        let mut newest_first: Vec<(u64, u64, &Source<'_>)> = (sources.iter())
            .filter_map(|source| {
                let (first, last) = source.id_range()?;
                Some((first, last, source))
            })
            .collect();
        newest_first.sort_unstable_by_key(|(first, ..)| Reverse(*first));
        if newest_first.windows(2).any(|pair| pair[1].1 >= pair[0].0) {
            return Err(Error::OverlappingSources);
        }
        let mut budget = Budget {
            steps: Steps::new(limits.steps.max(1)),
            candidates: limits.candidates.max(1),
        };
        for (first_id, _, source) in newest_first {
            if self.up_to.is_none_or(|up_to| up_to < first_id) {
                continue;
            }
            if budget.is_spent() {
                return Ok(true);
            }
            match self.scan(source, first_id, &mut budget, out) {
                Ok(Stop::Paused) => return Ok(true),
                Ok(Stop::Exhausted) => self.up_to = first_id.checked_sub(1),
                Err(reason) => return Err(Error::BrokenSegment { first_id, reason }),
            }
        }
        Ok(false)
    }

    fn scan(
        &mut self,
        source: &Source<'_>,
        first_id: u64,
        budget: &mut Budget,
        out: &mut Vec<u64>,
    ) -> Result<Stop, SegmentError> {
        let started_at = self.up_to;
        let unread = started_at.map_or(Ok(0), |up_to| source.ids_up_to(up_to))?;
        let Some(newest) = unread.checked_sub(1) else {
            return Ok(Stop::Exhausted);
        };
        let mut cursors = Vec::with_capacity(self.grams.len());
        for gram in &self.grams {
            budget.steps.spend(STEPS_PER_LOOKUP);
            match source.list(*gram)? {
                Some(list) => cursors.push(Cursor::new(list)),
                None => return Ok(Stop::Exhausted),
            }
        }
        cursors.sort_by_key(|cursor| cursor.list.count());

        let mut max = newest;
        let mut agreed = 0;
        loop {
            if agreed == cursors.len() {
                let id = source.id_between(max, first_id, self.up_to)?;
                out.push(id);
                self.up_to = id.checked_sub(1);
                budget.steps.spend(1);
                budget.candidates -= 1;
                agreed = 0;
                match max.checked_sub(1) {
                    Some(next) => max = next,
                    None => return Ok(Stop::Exhausted),
                }
            }
            if max < newest && budget.is_spent() {
                self.up_to = Some(source.id_between(max, first_id, self.up_to)?);
                if self.up_to == started_at {
                    return Err(SegmentError::Corrupt("document id"));
                }
                return Ok(Stop::Paused);
            }
            let Some(cursor) = cursors.get_mut(agreed) else {
                continue;
            };
            match cursor.seek(max, &mut budget.steps)? {
                None => return Ok(Stop::Exhausted),
                Some(found) if found == max => agreed += 1,
                Some(found) => {
                    max = found;
                    agreed = usize::from(agreed == 0);
                }
            }
        }
    }
}

impl<'a> Source<'a> {
    fn id_range(&self) -> Option<(u64, u64)> {
        match self {
            Self::Memory(index) => Some((index.first_id()?, index.last_id()?)),
            Self::Segment(segment) => Some((segment.first_id()?, segment.last_id()?)),
        }
    }

    fn ids_up_to(&self, id: u64) -> Result<u32, SegmentError> {
        match self {
            Self::Memory(index) => Some(index.ids_up_to(id)),
            Self::Segment(segment) => segment.ids_up_to(id),
        }
        .ok_or(SegmentError::Corrupt("document id"))
    }

    fn id_between(
        &self,
        ordinal: u32,
        first: u64,
        up_to: Option<u64>,
    ) -> Result<u64, SegmentError> {
        match self {
            Self::Memory(index) => index.id(ordinal),
            Self::Segment(segment) => segment.id(ordinal),
        }
        .filter(|id| *id >= first && Some(*id) <= up_to)
        .ok_or(SegmentError::Corrupt("document id"))
    }

    fn list(&self, gram: Gram) -> Result<Option<List<'a>>, SegmentError> {
        Ok(match self {
            Self::Memory(index) => index.list(gram).map(List::Memory),
            Self::Segment(segment) => segment.list(gram)?.map(List::Segment),
        })
    }
}

enum List<'a> {
    Memory(MemoryList<'a>),
    Segment(SegmentList<'a>),
}

impl List<'_> {
    fn count(&self) -> u32 {
        match self {
            Self::Memory(list) => list.count(),
            Self::Segment(list) => list.count(),
        }
    }

    fn load_up_to(&self, max: u32, block: &mut Block) -> Result<bool, SegmentError> {
        match self {
            Self::Memory(list) => Ok(list.load_up_to(max, block)),
            Self::Segment(list) => list.load_up_to(max, block),
        }
    }
}

struct Cursor<'a> {
    list: List<'a>,
    block: Block,
    at: usize,
}

impl<'a> Cursor<'a> {
    fn new(list: List<'a>) -> Self {
        Self {
            list,
            block: Block::empty(),
            at: 0,
        }
    }

    fn seek(&mut self, max: u32, steps: &mut Steps) -> Result<Option<u32>, SegmentError> {
        steps.spend(1);
        if self.block.values().first().is_none_or(|first| *first > max) {
            steps.spend(STEPS_PER_BLOCK);
            if !self.list.load_up_to(max, &mut self.block)? {
                return Ok(None);
            }
            self.at = self.block.values().len().saturating_sub(1);
        }
        let values = self.block.values();
        let is_here = |at: usize| values.get(at).is_some_and(|value| *value <= max);
        if !is_here(self.at) {
            let before = self.at.saturating_sub(1);
            self.at = if is_here(before) {
                before
            } else {
                let passed = values.get(..before).unwrap_or(values);
                passed
                    .partition_point(|value| *value <= max)
                    .saturating_sub(1)
            };
        }
        Ok(values.get(self.at).copied())
    }
}
