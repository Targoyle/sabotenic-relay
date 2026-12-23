use std::cmp::Reverse;
use std::collections::binary_heap::PeekMut;
use std::collections::{BinaryHeap, VecDeque};
use std::ops::{Bound, ControlFlow};
use std::sync::Arc;
use std::vec;

use heed::types::Bytes;
use heed::{RoRange, RoTxn};
use sabotenic_proto::{EventView, Filter, HyperLogLog, Id, KIND_GIFT_WRAP};

use crate::keys::{Index, Prefix, Short, Slot, Tail, short, tag_key};
use crate::record::Record;
use crate::store::{BYTES_PER_UNIT, Dbs, Store, parse_slot};
use crate::vanish::ErasingKeys;
use crate::viewer::{Range, Viewer};
use crate::{Result, StoreError};

const MAX_AUTHOR_KIND_SOURCES: usize = 4096;
const COMPARISONS_PER_UNIT: usize = 16;
const MIN_ADDED_HEADS: usize = 4;
const PROBE_MIN_SOURCES: usize = 8;
const REPLACED_SOURCES_PER_PROBED_SOURCE: usize = 4;
const PROBED_ENTRIES_PER_SOURCE: usize = 2;
const PROBED_ENTRIES_PER_UNIT: usize = 2;
const PROBE_JUDGEMENT_INTERVAL: usize = 16;
const MIN_CURSORS_TO_READ_AHEAD: usize = 8;
const MAX_HEADS_READ_AHEAD: usize = 512;
const MAX_HEADS_READ_AHEAD_PER_SOURCE: usize = 16;
const MAX_HEADS_PER_REMAINING: usize = 4;
const DAMAGED_ENTRY: StoreError = StoreError::Corrupt("malformed index entry");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    More,
    Done,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Completeness {
    Complete,
    HasMore,
    Unknown,
}

#[derive(Debug)]
pub struct Query(Engine);

impl Query {
    pub fn new(filters: Vec<Filter>, now: u64) -> Self {
        Self::for_viewer(filters, now, Viewer::default())
    }

    pub fn for_viewer(filters: Vec<Filter>, now: u64, viewer: Viewer) -> Self {
        Self(Engine::new(filters, now, viewer))
    }

    pub fn sources_needed(filters: &[Filter]) -> usize {
        let can_return = |filter: &&Filter| !returns_nothing(filter);
        filters.iter().filter(can_return).map(count_sources).sum()
    }

    pub fn most_entries_held(sources: usize) -> usize {
        if sources < MIN_CURSORS_TO_READ_AHEAD {
            return sources;
        }
        let most_ahead = sources.saturating_mul(MAX_HEADS_READ_AHEAD_PER_SOURCE);
        sources.saturating_add(most_ahead.min(MAX_HEADS_READ_AHEAD))
    }

    pub fn is_done(&self) -> bool {
        self.0.is_done()
    }

    pub fn effort(&self) -> u64 {
        self.0.effort
    }

    pub fn may_have_withheld(&self) -> bool {
        self.0.may_have_withheld
    }

    pub fn has_returned(&self, record: &Record<'_>) -> bool {
        self.0.scans.iter().any(|scan| scan.has_returned(record))
    }
}

#[derive(Debug)]
pub struct Count {
    engine: Engine,
    total: u64,
    hll: Option<Box<HyperLogLog>>,
}

impl Count {
    pub fn new(filters: Vec<Filter>, now: u64) -> Self {
        Self::for_viewer(filters, now, Viewer::default())
    }

    pub fn for_viewer(mut filters: Vec<Filter>, now: u64, viewer: Viewer) -> Self {
        for filter in &mut filters {
            filter.limit = None;
        }
        Self {
            hll: HyperLogLog::for_filters(&filters).map(Box::new),
            engine: Engine::new(filters, now, viewer),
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

    pub fn hll(&self) -> Option<&HyperLogLog> {
        self.hll.as_deref()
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
        query
            .0
            .step(self, budget, Purpose::Return, |rec| match rec {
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

    pub fn completeness(&self, query: &Query) -> Result<Completeness> {
        let engine = &query.0;
        if !engine.is_done() {
            return Ok(Completeness::Unknown);
        }
        if engine.has_returned_everything() {
            return Ok(Completeness::Complete);
        }
        let Some((scan, slot)) = engine.first_unread_entry() else {
            return Ok(Completeness::Unknown);
        };
        let snapshot = self.snapshot()?;
        let Some(rec) = snapshot.record(slot.serial())? else {
            return Ok(Completeness::Unknown);
        };
        let is_left = scan.accepts(&rec, engine.now, &engine.viewer)? && !query.has_returned(&rec);
        Ok(if is_left {
            Completeness::HasMore
        } else {
            Completeness::Unknown
        })
    }

    pub fn count_step(&self, count: &mut Count, budget: usize) -> Result<Progress> {
        let Count { engine, total, hll } = count;
        let Some(hll) = hll else {
            return engine.step(self, budget, Purpose::Count, |_| {
                *total += 1;
                ControlFlow::Continue(())
            });
        };
        engine.step(self, budget, Purpose::CountWithPubkeys, |rec| {
            *total += 1;
            if let Some(rec) = rec {
                hll.add(rec.pubkey());
            }
            ControlFlow::Continue(())
        })
    }

    pub fn count_all(&self, filters: Vec<Filter>, now: u64) -> Result<u64> {
        let mut count = Count::new(filters, now);
        self.count_step(&mut count, usize::MAX)?;
        Ok(count.total())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Purpose {
    Return,
    Count,
    CountWithPubkeys,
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
    viewer: Viewer,
    effort: u64,
    may_have_left_out: bool,
    may_have_withheld: bool,
}

impl Engine {
    fn new(filters: Vec<Filter>, now: u64, viewer: Viewer) -> Self {
        let is_withheld = |filter: &Filter| {
            !returns_nothing(filter) && viewer.may_be_denied_in(Range::of(filter))
        };
        Self {
            may_have_left_out: filters.iter().any(is_skipped_by_limit),
            may_have_withheld: filters.iter().any(is_withheld),
            waiting: filters.into_iter(),
            scans: Vec::new(),
            now,
            viewer,
            effort: 0,
        }
    }

    fn is_done(&self) -> bool {
        !self.is_scanning() && self.waiting.as_slice().iter().all(returns_nothing)
    }

    fn is_scanning(&self) -> bool {
        self.scans.last().is_some_and(|scan| scan.end.is_none())
    }

    fn has_returned_everything(&self) -> bool {
        let reached_the_end = |scan: &Scan| matches!(scan.unread, Unread::Nothing);
        !self.may_have_left_out && self.scans.iter().all(reached_the_end)
    }

    fn first_unread_entry(&self) -> Option<(&Scan, Slot)> {
        self.scans.iter().find_map(|scan| match scan.unread {
            Unread::Entry(slot) => Some((scan, slot)),
            Unread::Nothing | Unread::Unknown => None,
        })
    }

    fn step(
        &mut self,
        store: &Store,
        budget: usize,
        purpose: Purpose,
        mut sink: impl FnMut(Option<&Record<'_>>) -> ControlFlow<()>,
    ) -> Result<Progress> {
        let mut meter = Meter::new(budget);
        let result = self.advance(store, &mut meter, purpose, &mut sink);
        self.effort = self.effort.saturating_add(meter.spent);
        self.may_have_left_out |= result.is_err();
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
        purpose: Purpose,
        sink: &mut impl FnMut(Option<&Record<'_>>) -> ControlFlow<()>,
    ) -> Result<()> {
        let (erasing, txn) = store.begin_reading()?;
        let has_removing = !store.dbs.removing.is_empty(&txn)?;
        while meter.left > 0 {
            if !self.is_scanning() {
                let Some(filter) = self.waiting.find(|filter| !returns_nothing(filter)) else {
                    break;
                };
                let is_first = self.scans.is_empty();
                let scan = Scan::new(filter, &self.viewer, purpose, is_first);
                self.scans.push(scan);
            }
            let Some((scan, earlier)) = self.scans.split_last_mut() else {
                break;
            };
            let ctx = Context {
                dbs: &store.dbs,
                txn: &txn,
                now: self.now,
                viewer: &self.viewer,
                has_removing,
                erasing: erasing.as_ref(),
                purpose,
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
    viewer: &'a Viewer,
    has_removing: bool,
    erasing: Option<&'a Arc<ErasingKeys>>,
    purpose: Purpose,
    earlier: &'a [Scan],
}

impl<'t> Context<'_, 't, '_> {
    fn is_removed(&self, slot: Slot) -> Result<bool> {
        Ok(self.has_removing && self.dbs.is_removed(self.txn, slot)?)
    }

    fn is_erased(&self, rec: &Record<'_>, slot: Slot, meter: &mut Meter) -> bool {
        let Some(erasing) = self.erasing else {
            return false;
        };
        if rec.kind() == KIND_GIFT_WRAP {
            meter.spend(rec.tag_count() / COMPARISONS_PER_UNIT);
        }
        erasing.hides(rec, slot)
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
    is_restricted: bool,
    may_list_unreadable: bool,
    counts_by_source: bool,
    comparisons_per_tag: usize,
    remaining: Option<u64>,
    probe: Option<Box<Probe>>,
    resume_after: Option<Tail>,

    opened: usize,
    tag_keys: Vec<Short>,
    heads: BinaryHeap<Reverse<Head>>,
    pending: VecDeque<Slot>,
    end: Option<End>,
    unread: Unread,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Head {
    tail: Tail,
    source: usize,
    skip: bool,
    precedes_unread: bool,
}

#[derive(Debug, Clone, Copy)]
enum End {
    All,
    At { created_at: u64, id: Id },
}

#[derive(Debug, Clone, Copy)]
enum Unread {
    Unknown,
    Nothing,
    Entry(Slot),
}

#[derive(Debug)]
struct Probe {
    fallback: Plan,
    examined: usize,
    matched: usize,
    next_judgement: usize,
    passed: Option<Passed>,
}

#[derive(Debug, Clone, Copy)]
struct Passed {
    started_at: u64,
    last: Tail,
}

impl Probe {
    fn new(filter: &Filter, fallback: Plan) -> Option<(Plan, Self)> {
        if !matches!(fallback.sources, Sources::AuthorKinds | Sources::Authors) {
            return None;
        }
        let plan = Plan {
            settled_by_index: false,
            ..Plan::by_kinds_or_time(filter.kinds.as_deref().map(count_distinct))
        };
        let probe = Self {
            fallback,
            examined: 0,
            matched: 0,
            next_judgement: PROBE_JUDGEMENT_INTERVAL,
            passed: None,
        };
        let replaced = fallback.source_count;
        let opens_far_fewer = replaced >= PROBE_MIN_SOURCES
            && plan
                .source_count
                .saturating_mul(REPLACED_SOURCES_PER_PROBED_SOURCE)
                <= replaced;
        let most = probe.most_entries() as u64;
        let may_finish = filter.since.is_some() || filter.limit.is_some_and(|limit| limit <= most);
        (opens_far_fewer && may_finish).then_some((plan, probe))
    }

    fn most_entries(&self) -> usize {
        self.fallback
            .source_count
            .saturating_mul(PROBED_ENTRIES_PER_SOURCE)
    }

    fn count_candidate(&mut self) -> usize {
        self.examined += 1;
        usize::from(self.examined.is_multiple_of(PROBED_ENTRIES_PER_UNIT))
    }

    fn pass_group(&mut self, first: Tail) {
        let started_at = self.passed.map(|passed| passed.started_at);
        self.passed = Some(Passed {
            started_at: started_at.unwrap_or(first.created_at()),
            last: first.last_of_same_order(),
        });
    }

    fn has_passed_all_before(&self, next: Tail) -> bool {
        self.passed.is_none_or(|passed| passed.last < next)
    }

    fn should_continue(&mut self, since: Option<u64>, remaining: Option<u64>) -> bool {
        let Some(passed) = self.passed else {
            return true;
        };
        let most = self.most_entries();
        if self.examined >= most {
            return false;
        }
        if self.examined < self.next_judgement {
            return true;
        }
        let judged_intervals = self.examined / PROBE_JUDGEMENT_INTERVAL;
        self.next_judgement = (judged_intervals + 1).saturating_mul(PROBE_JUDGEMENT_INTERVAL);
        let secs_before = |at| passed.started_at.saturating_sub(at);
        Outlook {
            examined: self.examined,
            most,
            matched: self.matched,
            remaining,
            covered_secs: secs_before(passed.last.created_at()),
            total_secs: since.map(secs_before),
        }
        .expects_completion()
    }
}

#[derive(Debug, Clone, Copy)]
struct Outlook {
    examined: usize,
    most: usize,
    matched: usize,
    remaining: Option<u64>,
    covered_secs: u64,
    total_secs: Option<u64>,
}

impl Outlook {
    fn expects_completion(self) -> bool {
        let product = |entries: usize, factor: u64| entries as u128 * u128::from(factor);
        let reaches_limit = self.remaining.is_some_and(|remaining| {
            let most_matched = self.matched as u128 + 2 * self.matched.isqrt() as u128 + 2;
            let left = self.most.saturating_sub(self.examined) as u128;
            product(self.examined, remaining) <= most_matched.saturating_mul(left)
        });
        let reaches_since = self.total_secs.is_some_and(|total_secs| {
            let fewest_examined = self.examined.saturating_sub(2 * self.examined.isqrt());
            product(fewest_examined, total_secs) <= product(self.most, self.covered_secs)
        });
        reaches_limit || reaches_since
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceLeft {
    Unread,
    Nothing,
}

struct Cursor<'t> {
    entries: RoRange<'t, Bytes, Bytes>,
    prefix_len: usize,
}

impl Cursor<'_> {
    #[inline(always)]
    fn next(&mut self, source: usize, kinds: Option<&[u16]>) -> Option<Result<Head>> {
        let (key, value) = match self.entries.next()? {
            Ok(entry) => entry,
            Err(error) => return Some(Err(error.into())),
        };
        let skip = match kinds {
            Some(kinds) => value
                .try_into()
                .map(u16::from_be_bytes)
                .ok()
                .map(|kind| kinds.binary_search(&kind).is_err()),
            None => Some(false),
        };
        let head = Tail::parse(key, self.prefix_len)
            .zip(skip)
            .map(|(tail, skip)| Head {
                tail,
                source,
                skip,
                precedes_unread: true,
            });
        Some(head.ok_or(DAMAGED_ENTRY))
    }

    fn read_ahead(
        &mut self,
        most: usize,
        source: usize,
        kinds: Option<&[u16]>,
        ahead: &mut Vec<Reverse<Head>>,
    ) -> SourceLeft {
        for _ in 0..most {
            match self.next(source, kinds) {
                Some(Ok(head)) => ahead.push(Reverse(Head {
                    precedes_unread: false,
                    ..head
                })),
                Some(Err(_)) => return SourceLeft::Unread,
                None => return SourceLeft::Nothing,
            }
        }
        SourceLeft::Unread
    }
}

impl Scan {
    fn new(mut filter: Filter, viewer: &Viewer, purpose: Purpose, is_first: bool) -> Self {
        sort_values(&mut filter);
        let is_restricted = viewer.may_be_denied_in(Range::of(&filter));
        let without_probe = Plan::new(&filter);
        let returns_events = purpose == Purpose::Return;
        let probing = if returns_events {
            Probe::new(&filter, without_probe)
        } else {
            None
        };
        let (plan, probe) = match probing {
            Some((plan, probe)) => (plan, Some(Box::new(probe))),
            None => (without_probe, None),
        };
        let lists_unreadable = |plan: &Plan| viewer.may_be_denied_in(plan.listed_range(&filter));
        let may_list_unreadable = lists_unreadable(&plan)
            || probe
                .as_ref()
                .is_some_and(|probe| lists_unreadable(&probe.fallback));
        let comparisons = |values: usize| 1 + values.checked_ilog2().unwrap_or(0) as usize;
        Self {
            counts_by_source: !returns_events
                && is_first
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
            is_restricted,
            may_list_unreadable,
            remaining: filter.limit,
            probe,
            resume_after: None,
            filter,
            opened: 0,
            heads: BinaryHeap::new(),
            pending: VecDeque::new(),
            end: None,
            unread: Unread::Unknown,
        }
    }

    fn run(
        &mut self,
        ctx: &Context<'_, '_, '_>,
        meter: &mut Meter,
        sink: &mut impl FnMut(Option<&Record<'_>>) -> ControlFlow<()>,
    ) -> Result<ControlFlow<()>> {
        let mut cursors = Vec::new();
        let flow = self.run_with(ctx, &mut cursors, meter, sink)?;
        if self.end.is_none() {
            self.read_ahead(&mut cursors);
        }
        Ok(flow)
    }

    fn run_with<'t>(
        &mut self,
        ctx: &Context<'_, 't, '_>,
        cursors: &mut Vec<Option<Cursor<'t>>>,
        meter: &mut Meter,
        sink: &mut impl FnMut(Option<&Record<'_>>) -> ControlFlow<()>,
    ) -> Result<ControlFlow<()>> {
        while self.end.is_none() && meter.left > 0 {
            if let Some(slot) = self.pending.pop_front() {
                if let Some(probe) = &mut self.probe {
                    meter.spend(probe.count_candidate());
                }
                if (self.examine(ctx, slot, self.is_restricted, meter, sink)?).is_break() {
                    return Ok(ControlFlow::Break(()));
                }
            } else if self.counts_by_source
                && let Some(Reverse(head)) = self.heads.pop()
            {
                let mut next = Some(head);
                let counted = self.count_entries(ctx, cursors, &mut next, meter, sink);
                self.heads.extend(next.map(Reverse));
                if counted?.is_break() {
                    return Ok(ControlFlow::Break(()));
                }
            } else if self.opened < self.plan.source_count {
                self.open_next_source(ctx, cursors, meter)?;
            } else if self.leaves_unpromising_probe() {
                cursors.clear();
            } else if !self.take_next_group(ctx, cursors, meter)? {
                self.finish(End::All);
            }
        }
        Ok(ControlFlow::Continue(()))
    }

    fn finish(&mut self, end: End) {
        self.end = Some(end);
        self.unread = match end {
            End::At { .. } if self.may_list_unreadable => Unread::Unknown,
            _ => self.next_unread(),
        };
        self.probe = None;
        self.tag_keys = Vec::new();
        self.heads = BinaryHeap::new();
        self.pending = VecDeque::new();
    }

    fn next_unread(&self) -> Unread {
        if self.opened < self.plan.source_count {
            return Unread::Unknown;
        }
        if self.pending.is_empty() && self.heads.is_empty() {
            return Unread::Nothing;
        }
        let next_head = || {
            let heads = self.heads.iter().map(|Reverse(head)| head);
            let next = heads.filter(|head| !head.skip).min();
            next.map(|head| head.tail.slot)
        };
        let next = self.pending.front().copied().or_else(next_head);
        next.map_or(Unread::Unknown, Unread::Entry)
    }

    fn leaves_unpromising_probe(&mut self) -> bool {
        let Some(&Reverse(next)) = self.heads.peek() else {
            return false;
        };
        let (since, remaining) = (self.filter.since, self.remaining);
        let is_unpromising = |probe: &mut Box<Probe>| {
            probe.has_passed_all_before(next.tail) && !probe.should_continue(since, remaining)
        };
        let Some(probe) = self.probe.take_if(is_unpromising) else {
            return false;
        };
        self.plan = probe.fallback;
        self.resume_after = probe.passed.map(|passed| passed.last);
        self.opened = 0;
        self.heads.clear();
        true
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
            self.read_head(ctx, cursors, source, self.resume_after, &mut damaged)?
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

    fn kind_of_source(&self, source: usize) -> Option<u16> {
        let kinds = match self.plan.sources {
            Sources::AuthorKinds | Sources::Kinds => self.filter.kinds.as_deref()?,
            _ => return None,
        };
        kinds.get(source.checked_rem(kinds.len())?).copied()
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
            precedes_unread: false,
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

        while let Some(head) = cursor.next(source, self.kinds_in_values()) {
            match head {
                Err(StoreError::Corrupt(_)) => *damaged = true,
                head => return head.map(Some),
            }
        }
        cursors[source] = None;
        Ok(None)
    }

    fn kinds_in_values(&self) -> Option<&[u16]> {
        match self.plan.sources {
            Sources::TagValues { .. } => self.filter.kinds.as_deref(),
            _ => None,
        }
    }

    fn read_ahead(&mut self, cursors: &mut [Option<Cursor<'_>>]) {
        let open = cursors.iter().flatten().count();
        let remaining = self.remaining.and_then(|left| usize::try_from(left).ok());
        let remaining = remaining.unwrap_or(usize::MAX);
        if open < MIN_CURSORS_TO_READ_AHEAD
            || remaining.saturating_mul(MAX_HEADS_PER_REMAINING) < self.heads.len()
        {
            return;
        }

        let mut heads = std::mem::take(&mut self.heads).into_vec();
        let most_heads = self.opened.saturating_add(MAX_HEADS_READ_AHEAD);
        let most_ahead = most_heads.saturating_sub(heads.len());
        let expected_twice = remaining.saturating_mul(2) / heads.len().max(1);
        let per_source = (MAX_HEADS_READ_AHEAD / open)
            .min(expected_twice)
            .clamp(1, MAX_HEADS_READ_AHEAD_PER_SOURCE);
        let kinds = self.kinds_in_values();
        let mut ahead = Vec::new();
        for Reverse(head) in &mut heads {
            let Some(Some(cursor)) = cursors.get_mut(head.source) else {
                continue;
            };
            if !head.precedes_unread {
                continue;
            }
            let first = ahead.len();
            let most = per_source.min(most_ahead.saturating_sub(first));
            let left = cursor.read_ahead(most, head.source, kinds, &mut ahead);
            head.precedes_unread = false;
            let last_read = ahead.get_mut(first..).and_then(<[_]>::last_mut);
            let last = last_read.map_or(head, |Reverse(last)| last);
            last.precedes_unread = left == SourceLeft::Unread;
        }
        heads.reserve_exact(ahead.len());
        heads.append(&mut ahead);
        self.heads = BinaryHeap::from(heads);
    }

    fn count_entries<'t>(
        &mut self,
        ctx: &Context<'_, 't, '_>,
        cursors: &mut Vec<Option<Cursor<'t>>>,
        next: &mut Option<Head>,
        meter: &mut Meter,
        sink: &mut impl FnMut(Option<&Record<'_>>) -> ControlFlow<()>,
    ) -> Result<ControlFlow<()>> {
        let is_open = next
            .and_then(|head| self.kind_of_source(head.source))
            .is_some_and(|kind| !ctx.viewer.restricts(kind));
        let may_be_unreadable = self.is_restricted && !is_open;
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
            let slot = head.tail.slot;
            if !head.skip && (self.examine(ctx, slot, may_be_unreadable, meter, sink)?).is_break() {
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
        let is_probing = self.probe.is_some();
        if let Some(probe) = &mut self.probe {
            probe.pass_group(first.tail);
        }
        let mut damaged = false;
        let mut failure = None;
        while let Some(&Reverse(head)) = self.heads.peek()
            && head.tail.order() == first.tail.order()
        {
            if !is_probing {
                meter.spend(1);
            }
            let next = if head.precedes_unread {
                self.read_head(ctx, cursors, head.source, Some(head.tail), &mut damaged)
            } else {
                Ok(None)
            };
            let next = match next {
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
        if is_probing && damaged {
            meter.spend(1);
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
        may_be_unreadable: bool,
        meter: &mut Meter,
        sink: &mut impl FnMut(Option<&Record<'_>>) -> ControlFlow<()>,
    ) -> Result<ControlFlow<()>> {
        let is_probing = self.probe.is_some();
        if !is_probing {
            meter.spend(1);
        }
        if ctx.is_removed(slot)? {
            return Ok(ControlFlow::Continue(()));
        }
        let settled_by_index = self.plan.settled_by_index
            && !may_be_unreadable
            && !slot.expires()
            && ctx.erasing.is_none();
        if settled_by_index && ctx.earlier.is_empty() {
            match ctx.purpose {
                Purpose::Return => {}
                Purpose::Count => return Ok(sink(None)),
                Purpose::CountWithPubkeys => {
                    let record = ctx.read_record(slot);
                    let flow = sink(record.as_ref().ok().and_then(Option::as_ref));
                    return record.map(|_| flow);
                }
            }
        }

        let record = ctx.read_record(slot);
        if is_probing && record.is_err() {
            meter.spend(1);
        }
        let Some(rec) = record? else {
            return Ok(ControlFlow::Continue(()));
        };
        if is_probing {
            if !self.lists_author_of(&rec) {
                return Ok(ControlFlow::Continue(()));
            }
            meter.spend(1);
        }
        let mut comparisons = self.comparisons(&rec);
        if self.is_restricted {
            comparisons = comparisons.saturating_add(ctx.viewer.comparisons(&rec));
        }
        meter.spend(comparisons / COMPARISONS_PER_UNIT);
        if ctx.is_erased(&rec, slot, meter) || !self.accepts(&rec, ctx.now, ctx.viewer)? {
            return Ok(ControlFlow::Continue(()));
        }

        if let Some(probe) = &mut self.probe {
            probe.matched += 1;
        }
        if let Some(remaining) = &mut self.remaining {
            *remaining = remaining.saturating_sub(1);
            if *remaining == 0 {
                let end = End::At {
                    created_at: rec.created_at(),
                    id: *rec.id(),
                };
                self.finish(end);
            }
        }
        let comparisons: usize = ctx.earlier.iter().map(|scan| scan.comparisons(&rec)).sum();
        meter.spend(comparisons / COMPARISONS_PER_UNIT);
        if ctx.earlier.iter().any(|scan| scan.has_returned(&rec)) {
            return Ok(ControlFlow::Continue(()));
        }
        if ctx.purpose == Purpose::Return {
            meter.spend(rec.json().len() / BYTES_PER_UNIT);
        }
        Ok(sink(Some(&rec)))
    }

    fn accepts(&self, rec: &Record<'_>, now: u64, viewer: &Viewer) -> Result<bool> {
        Ok(!rec.is_expired(now)
            && rec.matches(&self.filter)?
            && (!self.is_restricted || viewer.can_read(rec)))
    }

    fn lists_author_of(&self, rec: &Record<'_>) -> bool {
        let sorted_authors = self.filter.authors.as_deref();
        sorted_authors.is_none_or(|authors| authors.binary_search(rec.pubkey()).is_ok())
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
        Self::by_kinds_or_time(kinds)
    }

    fn listed_range<'f>(&self, filter: &'f Filter) -> Range<'f> {
        let whole = Range::of(filter);
        let Range {
            kinds,
            authors,
            tags,
        } = whole;
        let everything = Range::default();
        match self.sources {
            Sources::Ids => whole,
            Sources::AuthorKinds => Range {
                kinds,
                authors,
                ..everything
            },
            Sources::Authors => Range {
                authors,
                ..everything
            },
            Sources::TagValues { condition } => Range {
                tags: tags.get(condition..=condition).unwrap_or_default(),
                ..everything
            },
            Sources::Kinds => Range {
                kinds,
                ..everything
            },
            Sources::Everything => everything,
        }
    }

    fn by_kinds_or_time(distinct_kinds: Option<usize>) -> Self {
        let (sources, source_count) = match distinct_kinds {
            Some(kinds) => (Sources::Kinds, kinds),
            None => (Sources::Everything, 1),
        };
        Self {
            sources,
            source_count,
            settled_by_index: true,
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

fn is_skipped_by_limit(filter: &Filter) -> bool {
    filter.limit == Some(0) && !filter.is_empty_set()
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
        let scan = Scan::new(filter.clone(), &Viewer::default(), Purpose::Count, true);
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

    fn by_authors(authors: u8, kinds: Option<u16>) -> Filter {
        Filter {
            authors: Some((0..authors).map(|author| [author; 32]).collect()),
            kinds: kinds.map(|kinds| (0..kinds).collect()),
            since: Some(1),
            ..Default::default()
        }
    }

    fn probed(filter: &Filter) -> Option<(Index, usize)> {
        let by_filter = Plan::new(filter);
        let scan = Scan::new(filter.clone(), &Viewer::default(), Purpose::Return, true);
        let Some(probe) = scan.probe else {
            assert_eq!(scan.plan, by_filter);
            return None;
        };
        assert_eq!(probe.fallback, by_filter);
        assert_eq!(probe.most_entries(), by_filter.source_count * 2);
        assert!(!scan.plan.settled_by_index && !scan.counts_by_source);
        assert_eq!(
            Scan::new(filter.clone(), &Viewer::default(), Purpose::Count, true).plan,
            by_filter
        );
        Some((scan.plan.sources.index(), scan.plan.source_count))
    }

    #[test]
    fn 著者ごとの範囲が多いときだけ_kind_か時刻のインデックスを先に調べる() {
        assert_eq!(probed(&by_authors(7, Some(1))), None);
        assert_eq!(probed(&by_authors(8, Some(1))), Some((Index::Kind, 1)));
        assert_eq!(probed(&by_authors(7, None)), None);
        assert_eq!(probed(&by_authors(8, None)), Some((Index::Time, 1)));
        assert_eq!(probed(&by_authors(3, Some(100))), None);
        assert_eq!(probed(&by_authors(4, Some(100))), Some((Index::Kind, 100)));

        let too_many_pairs = by_authors(200, Some(50));
        assert_eq!(Plan::new(&too_many_pairs).sources, Sources::Authors);
        assert_eq!(probed(&too_many_pairs), Some((Index::Kind, 50)));
        assert_eq!(probed(&by_authors(200, Some(51))), None);

        let without_authors = Filter {
            authors: None,
            ..by_authors(0, Some(50))
        };
        assert_eq!(probed(&without_authors), None);
        let by_tag = Filter {
            tags: vec![tag(b't', &["1", "2", "3", "4", "5", "6", "7", "8"])],
            ..without_authors
        };
        assert_eq!(probed(&by_tag), None);
        let by_ids = Filter {
            ids: Some((0..50).map(|n| [n; 32]).collect()),
            ..by_authors(50, Some(1))
        };
        assert_eq!(probed(&by_ids), None);
    }

    #[test]
    fn 先行走査は期間の始まりか上限件数以下の_limit_があるときだけ使う() {
        let with = |since, limit| {
            probed(&Filter {
                since,
                until: Some(9),
                limit,
                ..by_authors(10, Some(2))
            })
        };
        let used = Some((Index::Kind, 2));
        assert_eq!(with(None, None), None);
        assert_eq!(with(Some(0), None), used);
        assert_eq!(with(None, Some(40)), used);
        assert_eq!(with(None, Some(41)), None);
        assert_eq!(with(None, Some(u64::MAX)), None);
        assert_eq!(with(Some(0), Some(u64::MAX)), used);
    }

    const HOPELESS: Outlook = Outlook {
        examined: 10,
        most: 40,
        matched: 0,
        remaining: None,
        covered_secs: 0,
        total_secs: None,
    };

    #[test]
    fn 一致した件数に余裕を足した割合で残り件数を満たせれば見込みがある() {
        let expects = |examined, matched, remaining| {
            let outlook = Outlook {
                examined,
                matched,
                remaining: Some(remaining),
                ..HOPELESS
            };
            outlook.expects_completion()
        };
        assert!(!HOPELESS.expects_completion());
        assert!(expects(10, 0, 6));
        assert!(!expects(10, 0, 7));
        assert!(expects(10, 1, 15));
        assert!(!expects(10, 1, 16));
        assert!(expects(10, 8, 42));
        assert!(!expects(10, 8, 43));
        assert!(!expects(39, 0, 1));
        assert!(!expects(39, 26, 1));
        assert!(expects(39, 27, 1));
        assert!(!expects(40, 40, 1));
        assert!(!expects(41, 41, 1));

        let without_limit = Outlook {
            matched: 10,
            ..HOPELESS
        };
        assert!(!without_limit.expects_completion());
    }

    #[test]
    fn 調べた件数から余裕を引いた密度で期間を読み切れれば見込みがある() {
        let expects = |examined, covered_secs, total_secs| {
            let outlook = Outlook {
                examined,
                covered_secs,
                total_secs: Some(total_secs),
                ..HOPELESS
            };
            outlook.expects_completion()
        };
        assert!(expects(10, 10, 100));
        assert!(!expects(10, 9, 100));
        assert!(!expects(10, 0, 1));
        assert!(expects(10, 0, 0));
        assert!(expects(39, 68, 100));
        assert!(!expects(39, 67, 100));
        for too_few_to_judge in [1, 2, 4] {
            assert!(expects(too_few_to_judge, 0, u64::MAX));
        }
        assert!(!expects(3, 0, 1));
        assert!(!expects(5, 0, 1));
    }

    #[test]
    fn 見込みの判定は値が大きくてもオーバーフローしない() {
        let largest = Outlook {
            examined: usize::MAX - 1,
            most: usize::MAX,
            matched: usize::MAX - 1,
            remaining: Some(u64::MAX),
            covered_secs: u64::MAX - 1,
            total_secs: Some(u64::MAX),
        };
        assert!(largest.expects_completion());
        let too_slow = Outlook {
            covered_secs: u64::MAX / 2,
            ..largest
        };
        assert!(!too_slow.expects_completion());
        let few_left = Outlook {
            remaining: Some(1),
            ..too_slow
        };
        assert!(few_left.expects_completion());
        let most_left = Outlook {
            examined: 1,
            matched: usize::MAX,
            ..too_slow
        };
        assert!(most_left.expects_completion());
    }

    fn passed_from_100_to_50(authors: u8) -> Probe {
        let filter = by_authors(authors, Some(1));
        let (_, mut probe) = Probe::new(&filter, Plan::new(&filter)).unwrap();
        assert!(probe.should_continue(None, None));
        for created_at in [100, 50] {
            probe.pass_group(Tail::new(created_at, &[0; 32], Slot::new(1, false)));
        }
        probe
    }

    #[test]
    fn 見込みは_16_件ごとに_1_回だけ判定し上限件数では必ず打ち切る() {
        for (authors, expected) in [
            (40, vec![16, 32, 48, 64, 80, 80]),
            (9, vec![16, 18, 18]),
            (8, vec![16, 16]),
        ] {
            let mut probe = passed_from_100_to_50(authors);
            let mut stopped_at = Vec::new();
            for examined in 1..=probe.most_entries() {
                probe.examined = examined;
                for _ in 0..2 {
                    if !probe.should_continue(None, None) {
                        stopped_at.push(examined);
                    }
                }
            }
            assert_eq!(stopped_at, expected);
        }
    }

    #[test]
    fn 複数の境界を一度に越えたら判定は_1_回だけで次の境界は調べた件数より後になる() {
        let mut probe = passed_from_100_to_50(40);
        let mut stops_at = |examined| {
            probe.examined = examined;
            !probe.should_continue(None, None)
        };
        assert!(!stops_at(15));
        assert!(stops_at(23));
        assert!(!stops_at(23));
        assert!(!stops_at(31));
        assert!(stops_at(50));
        assert!(!stops_at(63));
        assert!(stops_at(64));
        assert!(!stops_at(79));
        assert!(stops_at(85));
    }

    #[test]
    fn 同じ順位の項目が残っている間は取り出し済みとみなさない() {
        let filter = by_authors(9, Some(1));
        let (_, mut probe) = Probe::new(&filter, Plan::new(&filter)).unwrap();
        let at = |created_at, serial| Tail::new(created_at, &[0; 32], Slot::new(serial, false));
        assert!(probe.has_passed_all_before(at(100, 1)));
        probe.pass_group(at(100, 1));
        assert!(!probe.has_passed_all_before(at(100, 1)));
        assert!(!probe.has_passed_all_before(at(100, 2)));
        assert!(probe.has_passed_all_before(at(99, 1)));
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
