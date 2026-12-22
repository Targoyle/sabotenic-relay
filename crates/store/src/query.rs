use std::cmp::Reverse;
use std::collections::binary_heap::PeekMut;
use std::collections::{BinaryHeap, VecDeque};
use std::ops::{Bound, ControlFlow};

use heed::types::Bytes;
use heed::{RoRange, RoTxn};
use sabotenic_proto::{EventView, Filter, Id, TagFilter};

use crate::keys::{Index, Prefix, Slot, Tail, short};
use crate::record::Record;
use crate::store::{BYTES_PER_UNIT, Dbs, Store, parse_slot};
use crate::{Result, StoreError};

const MAX_AUTHOR_KIND_SOURCES: usize = 4096;
const COMPARISONS_PER_UNIT: usize = 16;
const DAMAGED_ENTRY: StoreError = StoreError::Corrupt("索引の項目の形が合わない");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    More,
    Done,
}

#[derive(Debug)]
pub struct Query(Engine);

impl Query {
    pub fn new(filters: Vec<Filter>, now: u64) -> Self {
        Self(Engine::new(filters, now))
    }

    pub fn is_done(&self) -> bool {
        self.0.is_done()
    }
}

#[derive(Debug)]
pub struct Count {
    engine: Engine,
    total: u64,
}

impl Count {
    pub fn new(mut filters: Vec<Filter>, now: u64) -> Self {
        for filter in &mut filters {
            filter.limit = None;
        }
        Self {
            engine: Engine::new(filters, now),
            total: 0,
        }
    }

    pub fn total(&self) -> u64 {
        self.total
    }

    pub fn is_done(&self) -> bool {
        self.engine.is_done()
    }
}

impl Store {
    pub fn query_step(
        &self,
        query: &mut Query,
        budget: usize,
        mut on_event: impl FnMut(&Record<'_>) -> ControlFlow<()>,
    ) -> Result<Progress> {
        query.0.step(self, budget, false, |rec| match rec {
            Some(rec) => on_event(rec),
            None => ControlFlow::Continue(()),
        })
    }

    pub fn query_all(
        &self,
        filters: Vec<Filter>,
        now: u64,
        on_event: impl FnMut(&Record<'_>) -> ControlFlow<()>,
    ) -> Result<()> {
        self.query_step(&mut Query::new(filters, now), usize::MAX, on_event)?;
        Ok(())
    }

    pub fn count_step(&self, count: &mut Count, budget: usize) -> Result<Progress> {
        let total = &mut count.total;
        count.engine.step(self, budget, true, |_| {
            *total += 1;
            ControlFlow::Continue(())
        })
    }

    pub fn count_all(&self, filters: Vec<Filter>, now: u64) -> Result<u64> {
        let mut count = Count::new(filters, now);
        self.count_step(&mut count, usize::MAX)?;
        Ok(count.total())
    }
}

#[derive(Debug)]
struct Engine {
    scans: Vec<Scan>,
    current: usize,
    now: u64,
}

impl Engine {
    fn new(filters: Vec<Filter>, now: u64) -> Self {
        Self {
            scans: filters.into_iter().map(Scan::new).collect(),
            current: 0,
            now,
        }
    }

    fn is_done(&self) -> bool {
        self.scans
            .iter()
            .skip(self.current)
            .all(|scan| scan.end.is_some())
    }

    fn step(
        &mut self,
        store: &Store,
        budget: usize,
        index_only: bool,
        mut sink: impl FnMut(Option<&Record<'_>>) -> ControlFlow<()>,
    ) -> Result<Progress> {
        let txn = store.env.read_txn()?;
        let has_removing = !store.dbs.removing.is_empty(&txn)?;
        let mut budget = budget.max(1);
        while budget > 0
            && let Some((scan, earlier)) = self
                .scans
                .get_mut(..=self.current)
                .and_then(<[Scan]>::split_last_mut)
        {
            let ctx = Context {
                dbs: &store.dbs,
                txn: &txn,
                now: self.now,
                has_removing,
                index_only,
                earlier,
            };
            if scan.run(&ctx, &mut budget, &mut sink)?.is_break() || scan.end.is_none() {
                break;
            }
            self.current += 1;
        }
        Ok(if self.is_done() {
            Progress::Done
        } else {
            Progress::More
        })
    }
}

struct Context<'a, 't, 'e> {
    dbs: &'a Dbs,
    txn: &'t RoTxn<'e>,
    now: u64,
    has_removing: bool,
    index_only: bool,
    earlier: &'a [Scan],
}

impl<'t> Context<'_, 't, '_> {
    fn is_removed(&self, slot: Slot) -> Result<bool> {
        Ok(self.has_removing && self.dbs.is_removed(self.txn, slot)?)
    }

    fn read_record(&self, slot: Slot) -> Result<Option<Record<'t>>> {
        self.dbs
            .events
            .get(self.txn, &slot.serial_key())?
            .map(Record::parse)
            .transpose()
    }
}

#[derive(Debug)]
struct Scan {
    filter: Filter,
    comparisons_per_tag: usize,
    source: Source,
    settled_by_index: bool,
    remaining: Option<u64>,

    opened: usize,
    heads: BinaryHeap<Reverse<Head>>,
    pending: VecDeque<Slot>,
    end: Option<End>,
}

#[derive(Debug)]
enum Source {
    Ids(Vec<Id>),
    Ranges {
        index: Index,
        prefixes: Vec<Prefix>,
        kinds: Option<Vec<u16>>,
        newest: Tail,
        oldest: Tail,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Head {
    tail: Tail,
    source: usize,
    skip: bool,
}

#[derive(Debug, Clone, Copy)]
enum End {
    Nothing,
    All,
    At { created_at: u64, id: Id },
}

type Cursor<'t> = RoRange<'t, Bytes, Bytes>;

impl Scan {
    fn new(filter: Filter) -> Self {
        let nothing = filter.is_empty_set() || filter.limit == Some(0);
        let (source, settled_by_index) = plan(&filter);
        let comparisons = |values: usize| 1 + values.checked_ilog2().unwrap_or(0) as usize;
        Self {
            comparisons_per_tag: filter
                .tags
                .iter()
                .map(|tag| comparisons(tag.values.len()))
                .sum(),
            source,
            settled_by_index,
            remaining: filter.limit,
            filter,
            opened: 0,
            heads: BinaryHeap::new(),
            pending: VecDeque::new(),
            end: nothing.then_some(End::Nothing),
        }
    }

    fn run(
        &mut self,
        ctx: &Context<'_, '_, '_>,
        budget: &mut usize,
        sink: &mut impl FnMut(Option<&Record<'_>>) -> ControlFlow<()>,
    ) -> Result<ControlFlow<()>> {
        let mut cursors = Vec::new();
        while self.end.is_none() && *budget > 0 {
            if let Some(slot) = self.pending.pop_front() {
                if self.examine(ctx, slot, budget, sink)?.is_break() {
                    return Ok(ControlFlow::Break(()));
                }
            } else if self.opened < self.source.len() {
                self.open_next_source(ctx, &mut cursors, budget)?;
            } else if !self.take_next_group(ctx, &mut cursors, budget)? {
                self.finish(End::All);
            }
        }
        Ok(ControlFlow::Continue(()))
    }

    fn finish(&mut self, end: End) {
        self.end = Some(end);
        self.heads = BinaryHeap::new();
        self.pending = VecDeque::new();
    }

    fn open_next_source<'t>(
        &mut self,
        ctx: &Context<'_, 't, '_>,
        cursors: &mut Vec<Option<Cursor<'t>>>,
        budget: &mut usize,
    ) -> Result<()> {
        spend(budget, 1);
        let source = self.opened;
        self.opened += 1;
        let mut damaged = false;
        let head = match &self.source {
            Source::Ids(ids) => match ids.get(source) {
                Some(id) => self.look_up_id(ctx, id, source, budget)?,
                None => None,
            },
            Source::Ranges { .. } => self.read_head(ctx, cursors, source, None, &mut damaged)?,
        };
        self.heads.extend(head.map(Reverse));
        if damaged {
            return Err(DAMAGED_ENTRY);
        }
        Ok(())
    }

    fn look_up_id(
        &self,
        ctx: &Context<'_, '_, '_>,
        id: &Id,
        source: usize,
        budget: &mut usize,
    ) -> Result<Option<Head>> {
        let Some(bytes) = ctx.dbs.index(Index::Id).get(ctx.txn, &short(id))? else {
            return Ok(None);
        };
        let slot = parse_slot(bytes)?;
        if ctx.is_removed(slot)? {
            return Ok(None);
        }
        let Some(rec) = ctx.read_record(slot)? else {
            return Ok(None);
        };
        spend(budget, self.comparisons(&rec) / COMPARISONS_PER_UNIT);
        Ok(rec.matches(&self.filter)?.then(|| Head {
            tail: Tail::new(rec.created_at(), rec.id(), slot),
            source,
            skip: false,
        }))
    }

    fn read_head<'t>(
        &self,
        ctx: &Context<'_, 't, '_>,
        cursors: &mut Vec<Option<Cursor<'t>>>,
        source: usize,
        after: Option<Tail>,
        damaged: &mut bool,
    ) -> Result<Option<Head>> {
        let Source::Ranges {
            index,
            prefixes,
            kinds,
            newest,
            oldest,
        } = &self.source
        else {
            return Ok(None);
        };
        let Some(prefix) = prefixes.get(source) else {
            return Ok(None);
        };

        if cursors.len() <= source {
            cursors.resize_with(source + 1, || None);
        }
        let cursor = match &mut cursors[source] {
            Some(cursor) => cursor,
            closed => {
                let start = prefix.key(after.unwrap_or(*newest));
                let end = prefix.key(*oldest);
                let range = (
                    match after {
                        Some(_) => Bound::Excluded(start.as_slice()),
                        None => Bound::Included(start.as_slice()),
                    },
                    Bound::Included(end.as_slice()),
                );
                closed.insert(ctx.dbs.index(*index).range(ctx.txn, &range)?)
            }
        };

        for entry in cursor.by_ref() {
            let (key, value) = entry?;
            let skip = match kinds {
                Some(kinds) => value
                    .try_into()
                    .map(u16::from_be_bytes)
                    .ok()
                    .map(|kind| kinds.binary_search(&kind).is_err()),
                None => Some(false),
            };
            match (Tail::parse(key, prefix.len()), skip) {
                (Some(tail), Some(skip)) => return Ok(Some(Head { tail, source, skip })),
                _ => *damaged = true,
            }
        }
        cursors[source] = None;
        Ok(None)
    }

    fn take_next_group<'t>(
        &mut self,
        ctx: &Context<'_, 't, '_>,
        cursors: &mut Vec<Option<Cursor<'t>>>,
        budget: &mut usize,
    ) -> Result<bool> {
        let Some(&Reverse(first)) = self.heads.peek() else {
            return Ok(false);
        };
        let mut slots: Vec<Slot> = Vec::new();
        let mut damaged = false;
        let mut failure = None;
        while let Some(&Reverse(head)) = self.heads.peek()
            && head.tail.order() == first.tail.order()
        {
            spend(budget, 1);
            let next =
                match self.read_head(ctx, cursors, head.source, Some(head.tail), &mut damaged) {
                    Ok(next) => next,
                    Err(error) => {
                        failure = Some(error);
                        break;
                    }
                };
            if let Some(mut top) = self.heads.peek_mut() {
                match next {
                    Some(next) => *top = Reverse(next),
                    None => {
                        PeekMut::pop(top);
                    }
                }
            }
            if !head.skip && slots.last() != Some(&head.tail.slot) {
                slots.push(head.tail.slot);
            }
        }

        if slots.len() > 1 {
            let mut with_id: Vec<(Id, Slot)> = Vec::with_capacity(slots.len());
            for slot in slots {
                spend(budget, 1);
                match ctx.read_record(slot) {
                    Ok(Some(rec)) => with_id.push((*rec.id(), slot)),
                    Ok(None) => {}
                    Err(_) => with_id.push(([u8::MAX; 32], slot)),
                }
            }
            with_id.sort_unstable();
            self.pending
                .extend(with_id.into_iter().map(|(_, slot)| slot));
        } else {
            self.pending.extend(slots);
        }
        match failure {
            Some(error) => Err(error),
            None if damaged => Err(DAMAGED_ENTRY),
            None => Ok(true),
        }
    }

    fn examine(
        &mut self,
        ctx: &Context<'_, '_, '_>,
        slot: Slot,
        budget: &mut usize,
        sink: &mut impl FnMut(Option<&Record<'_>>) -> ControlFlow<()>,
    ) -> Result<ControlFlow<()>> {
        spend(budget, 1);
        if ctx.is_removed(slot)? {
            return Ok(ControlFlow::Continue(()));
        }
        let settled_by_index = self.settled_by_index && !slot.expires();
        if ctx.index_only && settled_by_index && ctx.earlier.is_empty() {
            return Ok(sink(None));
        }

        let Some(rec) = ctx.read_record(slot)? else {
            return Ok(ControlFlow::Continue(()));
        };
        spend(budget, self.comparisons(&rec) / COMPARISONS_PER_UNIT);
        if rec.is_expired(ctx.now) || !rec.matches(&self.filter)? {
            return Ok(ControlFlow::Continue(()));
        }

        if let Some(remaining) = &mut self.remaining {
            *remaining = remaining.saturating_sub(1);
            if *remaining == 0 {
                self.finish(End::At {
                    created_at: rec.created_at(),
                    id: *rec.id(),
                });
            }
        }
        let comparisons: usize = ctx.earlier.iter().map(|scan| scan.comparisons(&rec)).sum();
        spend(budget, comparisons / COMPARISONS_PER_UNIT);
        if ctx.earlier.iter().any(|scan| scan.has_returned(&rec)) {
            return Ok(ControlFlow::Continue(()));
        }
        if !ctx.index_only {
            spend(budget, rec.json().len() / BYTES_PER_UNIT);
        }
        Ok(sink(Some(&rec)))
    }

    fn comparisons(&self, rec: &Record<'_>) -> usize {
        rec.tag_count()
            .saturating_mul(self.comparisons_per_tag)
            .saturating_add(1)
    }

    fn has_returned(&self, rec: &Record<'_>) -> bool {
        let within = match &self.end {
            None | Some(End::Nothing) => false,
            Some(End::All) => true,
            Some(End::At { created_at, id }) => {
                (Reverse(rec.created_at()), rec.id()) <= (Reverse(*created_at), id)
            }
        };
        within && self.filter.matches(rec)
    }
}

impl Source {
    fn len(&self) -> usize {
        match self {
            Self::Ids(ids) => ids.len(),
            Self::Ranges { prefixes, .. } => prefixes.len(),
        }
    }
}

fn spend(budget: &mut usize, cost: usize) {
    *budget = budget.saturating_sub(cost);
}

fn plan(filter: &Filter) -> (Source, bool) {
    if let Some(ids) = &filter.ids {
        return (Source::Ids(sorted(ids.clone())), false);
    }

    let kinds = filter.kinds.clone().map(sorted);
    let has_no_tags = filter.tags.is_empty();
    let (index, prefixes, kinds_of_tag, settled_by_index) = if let Some(authors) = &filter.authors {
        let authors = sorted(authors.clone());
        match kinds {
            Some(kinds) if authors.len().saturating_mul(kinds.len()) <= MAX_AUTHOR_KIND_SOURCES => {
                let prefixes = authors
                    .iter()
                    .flat_map(|author| kinds.iter().map(|&kind| Prefix::author_kind(author, kind)))
                    .collect();
                (Index::AuthorKind, prefixes, None, has_no_tags)
            }
            _ => {
                let prefixes = authors.iter().map(Prefix::author).collect();
                (
                    Index::Author,
                    prefixes,
                    None,
                    has_no_tags && kinds.is_none(),
                )
            }
        }
    } else if let Some(tag) = most_selective_tag(filter) {
        let prefixes = tag
            .values
            .iter()
            .map(|value| Prefix::tag(tag.name, value))
            .collect();
        (Index::Tag, prefixes, kinds, filter.tags.len() == 1)
    } else if let Some(kinds) = kinds {
        let prefixes = kinds.into_iter().map(Prefix::kind).collect();
        (Index::Kind, prefixes, None, true)
    } else {
        (Index::Time, vec![Prefix::time()], None, true)
    };

    let source = Source::Ranges {
        index,
        prefixes: sorted(prefixes),
        kinds: kinds_of_tag,
        newest: Tail::newest(filter.until),
        oldest: Tail::oldest(filter.since),
    };
    (source, settled_by_index)
}

fn most_selective_tag(filter: &Filter) -> Option<&TagFilter> {
    filter
        .tags
        .iter()
        .min_by_key(|tag| (tag.values.len(), !matches!(tag.name, b'e' | b'a' | b'd')))
}

fn sorted<T: Ord>(mut values: Vec<T>) -> Vec<T> {
    values.sort_unstable();
    values.dedup();
    values
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tag(name: u8, values: &[&str]) -> TagFilter {
        TagFilter {
            name,
            values: values.iter().map(|v| v.as_bytes().to_vec()).collect(),
        }
    }

    fn chosen(filter: &Filter) -> (Option<Index>, usize, bool) {
        let (source, settled_by_index) = plan(filter);
        let index = match &source {
            Source::Ids(_) => None,
            Source::Ranges { index, .. } => Some(*index),
        };
        (index, source.len(), settled_by_index)
    }

    #[test]
    fn 絞り込める順に索引を選び_残る条件があるかを見分ける() {
        let mut filter = Filter {
            ids: Some(vec![[1; 32], [1; 32]]),
            authors: Some(vec![[2; 32], [3; 32], [2; 32]]),
            kinds: Some(vec![1, 7, 1]),
            tags: vec![tag(b'e', &["x"]), tag(b'p', &["x"])],
            since: Some(1),
            until: Some(2),
            ..Default::default()
        };
        assert_eq!(chosen(&filter), (None, 1, false));

        filter.ids = None;
        assert_eq!(chosen(&filter), (Some(Index::AuthorKind), 4, false));
        let tags = std::mem::take(&mut filter.tags);
        assert_eq!(chosen(&filter), (Some(Index::AuthorKind), 4, true));
        let kinds = filter.kinds.take();
        assert_eq!(chosen(&filter), (Some(Index::Author), 2, true));
        filter.tags = tags;
        assert_eq!(chosen(&filter), (Some(Index::Author), 2, false));

        filter.authors = None;
        filter.kinds = kinds;
        assert_eq!(chosen(&filter), (Some(Index::Tag), 1, false));
        filter.tags.pop();
        assert_eq!(chosen(&filter), (Some(Index::Tag), 1, true));

        filter.tags.pop();
        assert_eq!(chosen(&filter), (Some(Index::Kind), 2, true));
        filter.kinds = None;
        assert_eq!(chosen(&filter), (Some(Index::Time), 1, true));
    }

    #[test]
    fn 著者と_kind_の組が多すぎるときは著者だけで引く() {
        let filter = Filter {
            authors: Some((0..100u8).map(|i| [i; 32]).collect()),
            kinds: Some((0..100).collect()),
            ..Default::default()
        };
        assert_eq!(chosen(&filter), (Some(Index::Author), 100, false));
    }

    #[test]
    fn タグは値の数が少ない条件を選ぶ() {
        let pick = |tags: Vec<TagFilter>| {
            let filter = Filter {
                tags,
                ..Default::default()
            };
            most_selective_tag(&filter).map(|tag| tag.name)
        };
        assert_eq!(pick(vec![]), None);
        assert_eq!(
            pick(vec![tag(b'e', &["a", "b"]), tag(b'p', &["a"])]),
            Some(b'p')
        );
        assert_eq!(pick(vec![tag(b'p', &["a"]), tag(b'e', &["a"])]), Some(b'e'));
    }
}
