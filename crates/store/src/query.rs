use std::cmp::Reverse;
use std::collections::binary_heap::PeekMut;
use std::collections::{BinaryHeap, VecDeque};
use std::ops::{Bound, ControlFlow};
use std::vec;

use heed::types::Bytes;
use heed::{RoRange, RoTxn};
use sabotenic_proto::{EventView, Filter, Id};

use crate::keys::{Index, Prefix, Short, Slot, Tail, short, tag_key};
use crate::record::Record;
use crate::store::{BYTES_PER_UNIT, Dbs, Store, parse_slot};
use crate::{Result, StoreError};

const MAX_AUTHOR_KIND_SOURCES: usize = 4096;
const COMPARISONS_PER_UNIT: usize = 16;
const MIN_ADDED_HEADS: usize = 4;
const DAMAGED_ENTRY: StoreError = StoreError::Corrupt("malformed index entry");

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

    pub fn sources_needed(filters: &[Filter]) -> usize {
        let can_return = |filter: &&Filter| !returns_nothing(filter);
        filters.iter().filter(can_return).map(count_sources).sum()
    }

    pub fn is_done(&self) -> bool {
        self.0.is_done()
    }

    pub fn effort(&self) -> u64 {
        self.0.effort
    }

    pub fn has_returned(&self, record: &Record<'_>) -> bool {
        self.0.scans.iter().any(|scan| scan.has_returned(record))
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

    pub fn sources_needed(filters: &[Filter]) -> usize {
        let can_match = |filter: &&Filter| !filter.is_empty_set();
        filters.iter().filter(can_match).map(count_sources).sum()
    }

    pub fn total(&self) -> u64 {
        self.total
    }

    pub fn is_done(&self) -> bool {
        self.engine.is_done()
    }

    pub fn effort(&self) -> u64 {
        self.engine.effort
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
struct Meter {
    left: usize,
    spent: u64,
}

impl Meter {
    fn new(budget: usize) -> Self {
        Self {
            left: budget.max(1),
            spent: 0,
        }
    }

    fn spend(&mut self, cost: usize) {
        self.left = self.left.saturating_sub(cost);
        self.spent = self.spent.saturating_add(cost as u64);
    }
}

#[derive(Debug)]
struct Engine {
    waiting: vec::IntoIter<Filter>,
    scans: Vec<Scan>,
    now: u64,
    effort: u64,
}

impl Engine {
    fn new(filters: Vec<Filter>, now: u64) -> Self {
        Self {
            waiting: filters.into_iter(),
            scans: Vec::new(),
            now,
            effort: 0,
        }
    }

    fn is_done(&self) -> bool {
        !self.is_scanning() && self.waiting.as_slice().iter().all(returns_nothing)
    }

    fn is_scanning(&self) -> bool {
        self.scans.last().is_some_and(|scan| scan.end.is_none())
    }

    fn step(
        &mut self,
        store: &Store,
        budget: usize,
        index_only: bool,
        mut sink: impl FnMut(Option<&Record<'_>>) -> ControlFlow<()>,
    ) -> Result<Progress> {
        let mut meter = Meter::new(budget);
        let result = self.advance(store, &mut meter, index_only, &mut sink);
        self.effort = self.effort.saturating_add(meter.spent);
        result?;
        Ok(if self.is_done() {
            Progress::Done
        } else {
            Progress::More
        })
    }

    fn advance(
        &mut self,
        store: &Store,
        meter: &mut Meter,
        index_only: bool,
        sink: &mut impl FnMut(Option<&Record<'_>>) -> ControlFlow<()>,
    ) -> Result<()> {
        let txn = store.env.read_txn()?;
        let has_removing = !store.dbs.removing.is_empty(&txn)?;
        while meter.left > 0 {
            if !self.is_scanning() {
                let Some(filter) = self.waiting.find(|filter| !returns_nothing(filter)) else {
                    break;
                };
                let only_counts = index_only && self.scans.is_empty();
                self.scans.push(Scan::new(filter, only_counts));
            }
            let Some((scan, earlier)) = self.scans.split_last_mut() else {
                break;
            };
            let ctx = Context {
                dbs: &store.dbs,
                txn: &txn,
                now: self.now,
                has_removing,
                index_only,
                earlier,
            };
            if scan.run(&ctx, meter, sink)?.is_break() {
                break;
            }
        }
        Ok(())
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
    plan: Plan,
    counts_by_source: bool,
    comparisons_per_tag: usize,
    remaining: Option<u64>,

    opened: usize,
    tag_keys: Vec<Short>,
    heads: BinaryHeap<Reverse<Head>>,
    pending: VecDeque<Slot>,
    end: Option<End>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Head {
    tail: Tail,
    source: usize,
    skip: bool,
}

#[derive(Debug, Clone, Copy)]
enum End {
    All,
    At { created_at: u64, id: Id },
}

struct Cursor<'t> {
    entries: RoRange<'t, Bytes, Bytes>,
    prefix_len: usize,
}

impl Scan {
    fn new(mut filter: Filter, only_counts: bool) -> Self {
        sort_values(&mut filter);
        let plan = Plan::new(&filter);
        let comparisons = |values: usize| 1 + values.checked_ilog2().unwrap_or(0) as usize;
        Self {
            counts_by_source: only_counts
                && plan.settled_by_index
                && has_separate_sources(&filter, &plan),
            comparisons_per_tag: filter
                .tags
                .iter()
                .map(|tag| comparisons(tag.values.len()))
                .sum(),
            tag_keys: match plan.sources {
                Sources::TagValues { .. } => Vec::with_capacity(plan.source_count),
                _ => Vec::new(),
            },
            plan,
            remaining: filter.limit,
            filter,
            opened: 0,
            heads: BinaryHeap::new(),
            pending: VecDeque::new(),
            end: None,
        }
    }

    fn run(
        &mut self,
        ctx: &Context<'_, '_, '_>,
        meter: &mut Meter,
        sink: &mut impl FnMut(Option<&Record<'_>>) -> ControlFlow<()>,
    ) -> Result<ControlFlow<()>> {
        let mut cursors = Vec::new();
        while self.end.is_none() && meter.left > 0 {
            if let Some(slot) = self.pending.pop_front() {
                if self.examine(ctx, slot, meter, sink)?.is_break() {
                    return Ok(ControlFlow::Break(()));
                }
            } else if self.counts_by_source
                && let Some(Reverse(head)) = self.heads.pop()
            {
                let mut next = Some(head);
                let counted = self.count_entries(ctx, &mut cursors, &mut next, meter, sink);
                self.heads.extend(next.map(Reverse));
                if counted?.is_break() {
                    return Ok(ControlFlow::Break(()));
                }
            } else if self.opened < self.plan.source_count {
                self.open_next_source(ctx, &mut cursors, meter)?;
            } else if !self.take_next_group(ctx, &mut cursors, meter)? {
                self.finish(End::All);
            }
        }
        Ok(ControlFlow::Continue(()))
    }

    fn finish(&mut self, end: End) {
        self.end = Some(end);
        self.tag_keys = Vec::new();
        self.heads = BinaryHeap::new();
        self.pending = VecDeque::new();
    }

    fn open_next_source<'t>(
        &mut self,
        ctx: &Context<'_, 't, '_>,
        cursors: &mut Vec<Option<Cursor<'t>>>,
        meter: &mut Meter,
    ) -> Result<()> {
        meter.spend(1);
        let source = self.opened;
        self.opened += 1;
        let mut damaged = false;
        let head = if self.plan.sources == Sources::Ids {
            self.look_up_id(ctx, source, meter)?
        } else {
            self.tag_keys.extend(self.hash_tag_value(source));
            self.read_head(ctx, cursors, source, None, &mut damaged)?
        };
        if let Some(head) = head {
            self.add_head(head);
        }
        if damaged {
            return Err(DAMAGED_ENTRY);
        }
        Ok(())
    }

    fn add_head(&mut self, head: Head) {
        let len = self.heads.len();
        if len == self.heads.capacity() {
            let not_yet_added = self.plan.source_count.saturating_sub(head.source);
            let additional = len.max(MIN_ADDED_HEADS).min(not_yet_added);
            self.heads.reserve_exact(additional);
        }
        self.heads.push(Reverse(head));
    }

    fn hash_tag_value(&self, source: usize) -> Option<Short> {
        let Sources::TagValues { condition } = self.plan.sources else {
            return None;
        };
        let tag = self.filter.tags.get(condition)?;
        Some(tag_key(tag.name, tag.values.get(source)?))
    }

    fn prefix(&self, source: usize) -> Option<Prefix> {
        let authors = self.filter.authors.as_deref().unwrap_or_default();
        let kinds = self.filter.kinds.as_deref().unwrap_or_default();
        match self.plan.sources {
            Sources::Ids => None,
            Sources::AuthorKinds => {
                let author = authors.get(source.checked_div(kinds.len())?)?;
                let kind = kinds.get(source.checked_rem(kinds.len())?)?;
                Some(Prefix::author_kind(author, *kind))
            }
            Sources::Authors => authors.get(source).map(Prefix::author),
            Sources::TagValues { .. } => self.tag_keys.get(source).map(Prefix::tag),
            Sources::Kinds => kinds.get(source).copied().map(Prefix::kind),
            Sources::Everything => Some(Prefix::time()),
        }
    }

    fn look_up_id(
        &self,
        ctx: &Context<'_, '_, '_>,
        source: usize,
        meter: &mut Meter,
    ) -> Result<Option<Head>> {
        let Some(id) = self.filter.ids.as_ref().and_then(|ids| ids.get(source)) else {
            return Ok(None);
        };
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
        meter.spend(self.comparisons(&rec) / COMPARISONS_PER_UNIT);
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
        let kinds = match self.plan.sources {
            Sources::TagValues { .. } => self.filter.kinds.as_deref(),
            _ => None,
        };

        if cursors.len() <= source {
            cursors.resize_with(source + 1, || None);
        }
        let cursor = match &mut cursors[source] {
            Some(cursor) => cursor,
            closed => {
                let Some(prefix) = self.prefix(source) else {
                    return Ok(None);
                };
                let start = prefix.key(after.unwrap_or(Tail::newest(self.filter.until)));
                let end = prefix.key(Tail::oldest(self.filter.since));
                let range = (
                    match after {
                        Some(_) => Bound::Excluded(start.as_slice()),
                        None => Bound::Included(start.as_slice()),
                    },
                    Bound::Included(end.as_slice()),
                );
                let index = ctx.dbs.index(self.plan.sources.index());
                closed.insert(Cursor {
                    entries: index.range(ctx.txn, &range)?,
                    prefix_len: prefix.len(),
                })
            }
        };

        for entry in cursor.entries.by_ref() {
            let (key, value) = entry?;
            let skip = match kinds {
                Some(kinds) => value
                    .try_into()
                    .map(u16::from_be_bytes)
                    .ok()
                    .map(|kind| kinds.binary_search(&kind).is_err()),
                None => Some(false),
            };
            match (Tail::parse(key, cursor.prefix_len), skip) {
                (Some(tail), Some(skip)) => return Ok(Some(Head { tail, source, skip })),
                _ => *damaged = true,
            }
        }
        cursors[source] = None;
        Ok(None)
    }

    fn count_entries<'t>(
        &mut self,
        ctx: &Context<'_, 't, '_>,
        cursors: &mut Vec<Option<Cursor<'t>>>,
        next: &mut Option<Head>,
        meter: &mut Meter,
        sink: &mut impl FnMut(Option<&Record<'_>>) -> ControlFlow<()>,
    ) -> Result<ControlFlow<()>> {
        while meter.left > 0
            && let Some(head) = *next
        {
            meter.spend(1);
            let mut damaged = false;
            *next = self.read_head(ctx, cursors, head.source, Some(head.tail), &mut damaged)?;
            if damaged {
                self.pending.extend((!head.skip).then_some(head.tail.slot));
                return Err(DAMAGED_ENTRY);
            }
            if !head.skip && self.examine(ctx, head.tail.slot, meter, sink)?.is_break() {
                return Ok(ControlFlow::Break(()));
            }
        }
        Ok(ControlFlow::Continue(()))
    }

    fn take_next_group<'t>(
        &mut self,
        ctx: &Context<'_, 't, '_>,
        cursors: &mut Vec<Option<Cursor<'t>>>,
        meter: &mut Meter,
    ) -> Result<bool> {
        let Some(&Reverse(first)) = self.heads.peek() else {
            return Ok(false);
        };
        let mut damaged = false;
        let mut failure = None;
        while let Some(&Reverse(head)) = self.heads.peek()
            && head.tail.order() == first.tail.order()
        {
            meter.spend(1);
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
            if !head.skip && self.pending.back() != Some(&head.tail.slot) {
                self.pending.push_back(head.tail.slot);
            }
        }

        if self.pending.len() > 1 {
            self.sort_pending_by_id(ctx, meter);
        }
        match failure {
            Some(error) => Err(error),
            None if damaged => Err(DAMAGED_ENTRY),
            None => Ok(true),
        }
    }

    fn sort_pending_by_id(&mut self, ctx: &Context<'_, '_, '_>, meter: &mut Meter) {
        let mut with_id: Vec<(Id, Slot)> = Vec::with_capacity(self.pending.len());
        for slot in self.pending.drain(..) {
            meter.spend(1);
            match ctx.read_record(slot) {
                Ok(Some(rec)) => with_id.push((*rec.id(), slot)),
                Ok(None) => {}
                Err(_) => with_id.push(([u8::MAX; 32], slot)),
            }
        }
        with_id.sort_unstable();
        self.pending
            .extend(with_id.into_iter().map(|(_, slot)| slot));
    }

    fn examine(
        &mut self,
        ctx: &Context<'_, '_, '_>,
        slot: Slot,
        meter: &mut Meter,
        sink: &mut impl FnMut(Option<&Record<'_>>) -> ControlFlow<()>,
    ) -> Result<ControlFlow<()>> {
        meter.spend(1);
        if ctx.is_removed(slot)? {
            return Ok(ControlFlow::Continue(()));
        }
        let settled_by_index = self.plan.settled_by_index && !slot.expires();
        if ctx.index_only && settled_by_index && ctx.earlier.is_empty() {
            return Ok(sink(None));
        }

        let Some(rec) = ctx.read_record(slot)? else {
            return Ok(ControlFlow::Continue(()));
        };
        meter.spend(self.comparisons(&rec) / COMPARISONS_PER_UNIT);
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
        meter.spend(comparisons / COMPARISONS_PER_UNIT);
        if ctx.earlier.iter().any(|scan| scan.has_returned(&rec)) {
            return Ok(ControlFlow::Continue(()));
        }
        if !ctx.index_only {
            meter.spend(rec.json().len() / BYTES_PER_UNIT);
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
            None => false,
            Some(End::All) => true,
            Some(End::At { created_at, id }) => {
                (Reverse(rec.created_at()), rec.id()) <= (Reverse(*created_at), id)
            }
        };
        within && self.filter.matches(rec)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sources {
    Ids,
    AuthorKinds,
    Authors,
    TagValues { condition: usize },
    Kinds,
    Everything,
}

impl Sources {
    fn index(self) -> Index {
        match self {
            Self::Ids => Index::Id,
            Self::AuthorKinds => Index::AuthorKind,
            Self::Authors => Index::Author,
            Self::TagValues { .. } => Index::Tag,
            Self::Kinds => Index::Kind,
            Self::Everything => Index::Time,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Plan {
    sources: Sources,
    source_count: usize,
    settled_by_index: bool,
}

impl Plan {
    fn new(filter: &Filter) -> Self {
        let plan = |sources, source_count, settled_by_index| Self {
            sources,
            source_count,
            settled_by_index,
        };
        if let Some(ids) = &filter.ids {
            return plan(Sources::Ids, count_distinct(ids), false);
        }
        let has_no_tags = filter.tags.is_empty();
        let kinds = filter.kinds.as_deref().map(count_distinct);
        if let Some(authors) = filter.authors.as_deref().map(count_distinct) {
            return match kinds.map(|kinds| authors.saturating_mul(kinds)) {
                Some(pairs) if pairs <= MAX_AUTHOR_KIND_SOURCES => {
                    plan(Sources::AuthorKinds, pairs, has_no_tags)
                }
                _ => plan(Sources::Authors, authors, has_no_tags && kinds.is_none()),
            };
        }
        if let Some((condition, values)) = most_selective_tag(filter) {
            let is_only_tag = filter.tags.len() == 1;
            return plan(Sources::TagValues { condition }, values, is_only_tag);
        }
        match kinds {
            Some(kinds) => plan(Sources::Kinds, kinds, true),
            None => plan(Sources::Everything, 1, true),
        }
    }
}

fn has_separate_sources(sorted: &Filter, plan: &Plan) -> bool {
    match plan.sources {
        Sources::Ids => false,
        Sources::AuthorKinds | Sources::Authors => {
            let authors = sorted.authors.as_deref().unwrap_or_default();
            authors.is_sorted_by(|a, b| short(a) < short(b))
        }
        Sources::TagValues { .. } => plan.source_count == 1,
        Sources::Kinds | Sources::Everything => true,
    }
}

fn returns_nothing(filter: &Filter) -> bool {
    filter.is_empty_set() || filter.limit == Some(0)
}

fn count_sources(filter: &Filter) -> usize {
    Plan::new(filter).source_count
}

fn most_selective_tag(filter: &Filter) -> Option<(usize, usize)> {
    let counts = filter.tags.iter().map(|tag| count_distinct(&tag.values));
    counts
        .enumerate()
        .zip(&filter.tags)
        .min_by_key(|((_, values), tag)| (*values, !matches!(tag.name, b'e' | b'a' | b'd')))
        .map(|(chosen, _)| chosen)
}

fn sort_values(filter: &mut Filter) {
    fn sort<T: Ord>(values: &mut Vec<T>) {
        values.sort_unstable();
        values.dedup();
    }
    filter.ids.iter_mut().for_each(sort);
    filter.authors.iter_mut().for_each(sort);
    filter.kinds.iter_mut().for_each(sort);
    filter.tags.iter_mut().for_each(|tag| sort(&mut tag.values));
}

fn count_distinct<T: Ord>(values: &[T]) -> usize {
    if values.is_sorted_by(|a, b| a < b) {
        return values.len();
    }
    let mut sorted: Vec<&T> = values.iter().collect();
    sorted.sort_unstable();
    sorted.dedup();
    sorted.len()
}

#[cfg(test)]
mod tests {
    use sabotenic_proto::TagFilter;

    use super::*;

    fn tag(name: u8, values: &[&str]) -> TagFilter {
        TagFilter {
            name,
            values: values.iter().map(|v| v.as_bytes().to_vec()).collect(),
        }
    }

    fn chosen(filter: &Filter) -> (Option<Index>, usize, bool) {
        let scan = Scan::new(filter.clone(), false);
        let Plan {
            sources,
            source_count,
            settled_by_index,
        } = scan.plan;
        assert_eq!(count_sources(filter), source_count);
        let index = (sources != Sources::Ids).then(|| sources.index());
        (index, source_count, settled_by_index)
    }

    #[test]
    fn 絞り込み順で索引を選び残余条件の有無を判定する() {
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
    fn 著者と_kind_の組が上限超過のときは著者索引のみで引く() {
        let filter = Filter {
            authors: Some((0..100u8).map(|i| [i; 32]).collect()),
            kinds: Some((0..100).collect()),
            ..Default::default()
        };
        assert_eq!(chosen(&filter), (Some(Index::Author), 100, false));
    }

    #[test]
    fn タグ条件は値数が少ない条件を優先する() {
        let pick = |tags: Vec<TagFilter>| {
            let filter = Filter {
                tags,
                ..Default::default()
            };
            most_selective_tag(&filter).map(|(condition, _)| filter.tags[condition].name)
        };
        assert_eq!(pick(vec![]), None);
        assert_eq!(
            pick(vec![tag(b'e', &["a", "b"]), tag(b'p', &["a"])]),
            Some(b'p')
        );
        assert_eq!(pick(vec![tag(b'p', &["a"]), tag(b'e', &["a"])]), Some(b'e'));
    }
}
