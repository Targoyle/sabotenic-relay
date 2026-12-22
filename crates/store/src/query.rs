use std::cmp::Reverse;
use std::collections::binary_heap::PeekMut;
use std::collections::{BinaryHeap, VecDeque};
use std::ops::{Bound, ControlFlow};

use heed::types::Bytes;
use heed::{RoRange, RoTxn};
use sabotenic_proto::{EventView, Filter, Id};

use crate::keys::{Index, Prefix, Slot, Tail, short};
use crate::record::Record;
use crate::store::{Dbs, Store};
use crate::{Result, StoreError};

const MAX_AUTHOR_KIND_SOURCES: usize = 4096;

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
    index_only: bool,
    earlier: &'a [Scan],
}

#[derive(Debug)]
struct Scan {
    filter: Filter,
    source: Source,
    residual: Filter,
    residual_is_empty: bool,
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
        let (source, residual) = plan(&filter);
        Self {
            source,
            residual_is_empty: residual == Filter::default(),
            residual,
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
                *budget -= 1;
                if self.examine(ctx, slot, sink)?.is_break() {
                    return Ok(ControlFlow::Break(()));
                }
            } else if self.opened < self.source.len() {
                *budget -= 1;
                self.open_next_source(ctx, &mut cursors)?;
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
    ) -> Result<()> {
        let source = self.opened;
        self.opened += 1;
        let head = match &self.source {
            Source::Ids(ids) => match ids.get(source) {
                Some(id) => self.look_up_id(ctx, id, source)?,
                None => None,
            },
            Source::Ranges { .. } => self.read_head(ctx, cursors, source, None)?,
        };
        self.heads.extend(head.map(Reverse));
        Ok(())
    }

    fn look_up_id(
        &self,
        ctx: &Context<'_, '_, '_>,
        id: &Id,
        source: usize,
    ) -> Result<Option<Head>> {
        let Some(bytes) = ctx.dbs.index(Index::Id).get(ctx.txn, &short(id))? else {
            return Ok(None);
        };
        let slot =
            Slot::from_bytes(bytes).ok_or(StoreError::Corrupt("索引の値の長さが合わない"))?;
        let Some(rec) = read_record(ctx, slot)? else {
            return Ok(None);
        };
        Ok(rec.matches(&self.residual)?.then(|| Head {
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

        let Some(entry) = cursor.next() else {
            cursors[source] = None;
            return Ok(None);
        };
        let (key, value) = entry?;
        let tail = Tail::parse(key, prefix.len())
            .ok_or(StoreError::Corrupt("索引のキーの長さが合わない"))?;
        let skip = match kinds {
            Some(kinds) => {
                let kind = value
                    .try_into()
                    .map(u16::from_be_bytes)
                    .map_err(|_| StoreError::Corrupt("タグの索引の値の長さが合わない"))?;
                kinds.binary_search(&kind).is_err()
            }
            None => false,
        };
        Ok(Some(Head { tail, source, skip }))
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
        while let Some(&Reverse(head)) = self.heads.peek()
            && head.tail.order() == first.tail.order()
        {
            *budget = budget.saturating_sub(1);
            let next = self.read_head(ctx, cursors, head.source, Some(head.tail));
            if let Some(mut top) = self.heads.peek_mut() {
                match next {
                    Ok(Some(next)) => *top = Reverse(next),
                    Ok(None) | Err(_) => {
                        PeekMut::pop(top);
                    }
                }
            }
            next?;
            if !head.skip && slots.last() != Some(&head.tail.slot) {
                slots.push(head.tail.slot);
            }
        }

        if slots.len() > 1 {
            let mut with_id: Vec<(Id, Slot)> = Vec::with_capacity(slots.len());
            for slot in slots {
                *budget = budget.saturating_sub(1);
                match read_record(ctx, slot) {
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
        Ok(true)
    }

    fn examine(
        &mut self,
        ctx: &Context<'_, '_, '_>,
        slot: Slot,
        sink: &mut impl FnMut(Option<&Record<'_>>) -> ControlFlow<()>,
    ) -> Result<ControlFlow<()>> {
        let settled_by_index = self.residual_is_empty && !slot.expires();
        if ctx.index_only && settled_by_index && ctx.earlier.is_empty() {
            return Ok(sink(None));
        }

        let Some(rec) = read_record(ctx, slot)? else {
            return Ok(ControlFlow::Continue(()));
        };
        if rec.is_expired(ctx.now) || !self.residual_is_empty && !rec.matches(&self.residual)? {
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
        if ctx.earlier.iter().any(|scan| scan.has_returned(&rec)) {
            return Ok(ControlFlow::Continue(()));
        }
        Ok(sink(Some(&rec)))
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

fn read_record<'t>(ctx: &Context<'_, 't, '_>, slot: Slot) -> Result<Option<Record<'t>>> {
    ctx.dbs
        .events
        .get(ctx.txn, &slot.serial_key())?
        .map(Record::parse)
        .transpose()
}

fn plan(filter: &Filter) -> (Source, Filter) {
    let mut residual = filter.clone();
    residual.limit = None;

    if let Some(ids) = &filter.ids {
        return (Source::Ids(sorted(ids.clone())), residual);
    }

    residual.since = None;
    residual.until = None;

    let mut tag_kinds = None;
    let (index, prefixes) = if let Some(authors) = residual.authors.take() {
        let authors = sorted(authors);
        let kinds = sorted(filter.kinds.clone().unwrap_or_default());
        let pairs = authors.len().saturating_mul(kinds.len());
        if filter.kinds.is_some() && pairs <= MAX_AUTHOR_KIND_SOURCES {
            residual.kinds = None;
            let prefixes = authors
                .iter()
                .flat_map(|author| kinds.iter().map(|&kind| Prefix::author_kind(author, kind)))
                .collect();
            (Index::AuthorKind, prefixes)
        } else {
            (Index::Author, authors.iter().map(Prefix::author).collect())
        }
    } else if let Some(chosen) = most_selective_tag(filter) {
        let tag = residual.tags.remove(chosen);
        tag_kinds = residual.kinds.take().map(sorted);
        let prefixes = tag
            .values
            .iter()
            .map(|value| Prefix::tag(tag.name, value))
            .collect();
        (Index::Tag, prefixes)
    } else if let Some(kinds) = residual.kinds.take() {
        (Index::Kind, kinds.into_iter().map(Prefix::kind).collect())
    } else {
        (Index::Time, vec![Prefix::time()])
    };

    let source = Source::Ranges {
        index,
        prefixes: sorted(prefixes),
        kinds: tag_kinds,
        newest: Tail::newest(filter.until),
        oldest: Tail::oldest(filter.since),
    };
    (source, residual)
}

fn most_selective_tag(filter: &Filter) -> Option<usize> {
    let cost = |i: &usize| {
        let tag = &filter.tags[*i];
        (tag.values.len(), !matches!(tag.name, b'e' | b'a' | b'd'))
    };
    (0..filter.tags.len()).min_by_key(cost)
}

fn sorted<T: Ord>(mut values: Vec<T>) -> Vec<T> {
    values.sort_unstable();
    values.dedup();
    values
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

    fn chosen(filter: Filter) -> (Option<Index>, usize, Filter) {
        let (source, residual) = plan(&filter);
        let index = match &source {
            Source::Ids(_) => None,
            Source::Ranges { index, .. } => Some(*index),
        };
        (index, source.len(), residual)
    }

    #[test]
    fn 絞り込める順に索引を選ぶ() {
        let full = Filter {
            ids: Some(vec![[1; 32], [1; 32]]),
            authors: Some(vec![[2; 32], [3; 32], [2; 32]]),
            kinds: Some(vec![1, 7, 1]),
            tags: vec![tag(b'e', &["x"])],
            since: Some(1),
            until: Some(2),
            limit: Some(10),
        };
        let (index, sources, residual) = chosen(full.clone());
        assert_eq!((index, sources), (None, 1));
        assert_eq!(
            residual,
            Filter {
                limit: None,
                ..full.clone()
            }
        );

        let no_ids = Filter { ids: None, ..full };
        let (index, sources, residual) = chosen(no_ids.clone());
        assert_eq!((index, sources), (Some(Index::AuthorKind), 4));
        assert_eq!(
            residual,
            Filter {
                tags: vec![tag(b'e', &["x"])],
                ..Default::default()
            }
        );

        let (index, sources, _) = chosen(Filter {
            kinds: None,
            ..no_ids.clone()
        });
        assert_eq!((index, sources), (Some(Index::Author), 2));

        let no_authors = Filter {
            authors: None,
            ..no_ids
        };
        let (index, sources, residual) = chosen(no_authors.clone());
        assert_eq!((index, sources), (Some(Index::Tag), 1));
        assert_eq!(residual, Filter::default());

        let no_tags = Filter {
            tags: vec![],
            ..no_authors
        };
        let (index, sources, residual) = chosen(no_tags.clone());
        assert_eq!((index, sources), (Some(Index::Kind), 2));
        assert_eq!(residual, Filter::default());

        let (index, sources, residual) = chosen(Filter {
            kinds: None,
            ..no_tags
        });
        assert_eq!((index, sources), (Some(Index::Time), 1));
        assert_eq!(residual, Filter::default());
    }

    #[test]
    fn 著者と_kind_の組が多すぎるときは著者だけで引く() {
        let authors = (0..100u8).map(|i| [i; 32]).collect();
        let kinds: Vec<u16> = (0..100).collect();
        let (index, sources, residual) = chosen(Filter {
            authors: Some(authors),
            kinds: Some(kinds.clone()),
            ..Default::default()
        });
        assert_eq!((index, sources), (Some(Index::Author), 100));
        assert_eq!(residual.kinds, Some(kinds));
    }

    #[test]
    fn タグは値の数が少ない条件を選ぶ() {
        let pick = |tags: Vec<TagFilter>| {
            most_selective_tag(&Filter {
                tags,
                ..Default::default()
            })
        };
        assert_eq!(pick(vec![]), None);
        assert_eq!(
            pick(vec![tag(b'e', &["a", "b"]), tag(b'p', &["a"])]),
            Some(1)
        );
        assert_eq!(pick(vec![tag(b'p', &["a"]), tag(b'e', &["a"])]), Some(1));
    }
}
