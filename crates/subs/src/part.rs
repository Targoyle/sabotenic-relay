use sabotenic_proto::EventView;

use crate::{
    cost::count_step,
    draft::Draft,
    filter::{Compiled, Place, Probe},
    hash::SecretSeeded,
    kinds,
    memory::allocated,
    postings::{CHUNK, Owner},
    size::Size,
    slab::{NIL, Slab},
    steps::Steps,
    table::IdTable,
    terms::{Key, Terms},
};

const NEVER_MATCHES: u64 = u64::MAX;
const SLOTS_SCANNED_PER_STEP: usize = 64;

#[derive(Debug)]
pub(crate) struct Sub<K> {
    pub(crate) key: K,
    matched_generation: u64,
    pub(crate) size: Size,
    pub(crate) first_filter: u32,
    is_counted: bool,
}

#[derive(Debug)]
pub(crate) struct Listed<K> {
    pub(crate) compiled: Compiled,
    key_of_only_filter: Option<K>,
}

impl<K> Sub<K> {
    fn is_live(&self) -> bool {
        self.matched_generation != NEVER_MATCHES
    }
}

pub(crate) struct Part<K> {
    pub(crate) subs: Slab<Sub<K>>,
    by_key: IdTable,
    pub(crate) filters: Slab<Listed<K>>,
    last_seen_by_filter: Vec<u64>,
    pub(crate) heap_outside_slab: usize,
    pub(crate) terms: Terms,
    generation: u64,
    tags: Vec<u32>,
    live_filters: usize,
    counted_weight: usize,
    uncounted_weight: usize,
    dying: Vec<u32>,
    clearing: Option<Clearing>,
}

#[derive(Debug, Clone, Copy)]
struct Clearing {
    sub: u32,
    filter: u32,
    values_done: usize,
}

pub(crate) enum Scan {
    Found(u32),
    NotYet(u32),
    End,
}

impl<K> Part<K> {
    pub(crate) fn len(&self) -> usize {
        self.by_key.len()
    }

    pub(crate) fn filter_count(&self) -> usize {
        self.live_filters
    }

    pub(crate) fn has_dying_subs(&self) -> bool {
        self.clearing.is_some() || !self.dying.is_empty()
    }

    pub(crate) fn counted_weight(&self) -> usize {
        self.counted_weight
    }

    pub(crate) fn uncounted_weight(&self) -> usize {
        self.uncounted_weight
    }
}

impl<K: Copy + Eq> Part<K> {
    pub(crate) fn new(terms_hashing: SecretSeeded) -> Self {
        Self {
            subs: Slab::new(),
            by_key: IdTable::default(),
            filters: Slab::new(),
            last_seen_by_filter: Vec::new(),
            heap_outside_slab: 0,
            terms: Terms::new(terms_hashing),
            generation: 0,
            tags: Vec::new(),
            live_filters: 0,
            counted_weight: 0,
            uncounted_weight: 0,
            dying: Vec::new(),
            clearing: None,
        }
    }

    pub(crate) fn terms_hashing(&self) -> &SecretSeeded {
        &self.terms.hashing
    }

    pub(crate) fn find(&self, hash: u32, key: &K) -> Option<u32> {
        self.by_key.find(hash, |id| self.subs[id].key == *key)
    }

    pub(crate) fn values_of(&self, hash: u32, key: &K) -> Option<usize> {
        let id = self.find(hash, key)?;
        Some(self.subs[id].size.values)
    }

    pub(crate) fn add_hidden_sub(&mut self, key: K, size: Size, is_counted: bool) -> u32 {
        *self.weight_of(is_counted) += size.weight();
        self.subs.insert(Sub {
            key,
            matched_generation: NEVER_MATCHES,
            size,
            first_filter: NIL,
            is_counted,
        })
    }

    fn weight_of(&mut self, is_counted: bool) -> &mut usize {
        if is_counted {
            &mut self.counted_weight
        } else {
            &mut self.uncounted_weight
        }
    }

    fn set_counted(&mut self, id: u32, is_counted: bool) {
        let sub = &mut self.subs[id];
        let weight = sub.size.weight();
        let was_counted = std::mem::replace(&mut sub.is_counted, is_counted);
        *self.weight_of(was_counted) -= weight;
        *self.weight_of(is_counted) += weight;
    }

    pub(crate) fn publish(&mut self, hash: u32, id: u32) {
        self.set_counted(id, true);
        let sub = &mut self.subs[id];
        sub.matched_generation = 0;
        self.live_filters += sub.size.filters as usize;
        if sub.size.filters == 1 {
            self.filters[sub.first_filter].key_of_only_filter = Some(sub.key);
        }
        self.by_key.insert(hash, id);
    }

    pub(crate) fn withdraw(&mut self, hash: u32, id: u32) -> Size {
        self.by_key.remove(hash, id);
        let Sub {
            size, first_filter, ..
        } = self.subs[id];
        self.live_filters -= size.filters as usize;
        if size.filters == 1 {
            self.filters[first_filter].key_of_only_filter = None;
        }
        self.bury(id);
        size
    }

    fn bury(&mut self, id: u32) {
        self.set_counted(id, false);
        self.subs[id].matched_generation = NEVER_MATCHES;
        self.dying.push(id);
    }

    pub(crate) fn discard(&mut self, draft: Draft) {
        let sub = draft.sub;
        if let Some((filter, unposted)) = draft.into_unposted() {
            let filter = &mut self.filters[filter].compiled;
            self.heap_outside_slab -= filter.heap_bytes();
            filter.hand_over_to_rest(unposted);
            self.heap_outside_slab += filter.heap_bytes();
        }
        self.bury(sub);
    }

    pub(crate) fn next_live_sub(&self, from: u32, steps: &mut Steps) -> Scan {
        let mut id = from;
        while steps.are_left() {
            for _ in 0..SLOTS_SCANNED_PER_STEP {
                if !self.subs.has_slot(id) {
                    return Scan::End;
                }
                if self.subs.get(id).is_some_and(Sub::is_live) {
                    return Scan::Found(id);
                }
                id += 1;
            }
            steps.spend(1);
        }
        Scan::NotYet(id)
    }

    pub(crate) fn add_filter(&mut self, mut compiled: Compiled) -> u32 {
        let id = self.filters.next_id();
        let first = &mut self.subs[compiled.sub].first_filter;
        compiled.next_in_sub = std::mem::replace(first, id);
        self.heap_outside_slab += compiled.heap_bytes();
        let inserted = self.filters.insert(Listed {
            compiled,
            key_of_only_filter: None,
        });
        debug_assert_eq!(inserted, id);
        if id as usize >= self.last_seen_by_filter.len() {
            let room = self.last_seen_by_filter.len() * 3 / 2;
            self.last_seen_by_filter = vec![0; room.max(id as usize + 1)];
        }
        id
    }

    pub(crate) fn clear_some(&mut self, steps: &mut Steps) {
        while steps.are_left() {
            let Some(mut clearing) = self.clearing.take().or_else(|| self.next_to_clear()) else {
                return;
            };
            if clearing.filter == NIL {
                let sub = self.subs.remove(clearing.sub);
                self.uncounted_weight -= sub.size.weight();
                steps.spend(1);
                continue;
            }
            if self.clear_filter(clearing.filter, &mut clearing.values_done, steps) {
                let filter = self.filters.remove(clearing.filter).compiled;
                self.heap_outside_slab -= filter.heap_bytes();
                clearing.filter = filter.next_in_sub;
                clearing.values_done = 0;
                steps.spend(1);
            }
            self.clearing = Some(clearing);
        }
    }

    fn next_to_clear(&mut self) -> Option<Clearing> {
        let Some(sub) = self.dying.pop() else {
            self.dying = Vec::new();
            return None;
        };
        Some(Clearing {
            sub,
            filter: self.subs[sub].first_filter,
            values_done: 0,
        })
    }

    fn clear_filter(&mut self, id: u32, values_done: &mut usize, steps: &mut Steps) -> bool {
        let filter = &mut self.filters[id].compiled;
        let places = std::mem::take(&mut filter.places);
        let rest = filter.rest.take();

        let posted = places.as_slice();
        let count = steps.take(posted.len().saturating_sub(*values_done));
        for place in posted.iter().skip(*values_done).take(count) {
            if place.is_posted() {
                self.unpost(*place);
            }
        }
        *values_done += count;

        let held = rest.as_ref().map_or(0, |rest| rest.len());
        if let Some(held_done) = values_done.checked_sub(posted.len()) {
            let count = steps.take(held.saturating_sub(held_done));
            let ids = rest.iter().flat_map(|rest| rest.ids());
            for &id in ids.skip(held_done).take(count) {
                self.terms.release(id);
            }
            *values_done += count;
        }
        let is_cleared = *values_done >= posted.len() + held;

        let filter = &mut self.filters[id].compiled;
        filter.places = places;
        filter.rest = rest;
        is_cleared
    }

    fn unpost(&mut self, place: Place) {
        if let Some(moved) = self.terms.unpost(place.term, place.pos) {
            let places = self.filters[moved.filter].compiled.places.as_mut_slice();
            places[moved.slot as usize].pos = place.pos;
        }
    }

    pub(crate) fn release_next_empty_segment(&mut self) -> Option<usize> {
        (self.subs.release_next_empty_segment())
            .or_else(|| self.filters.release_next_empty_segment())
            .or_else(|| self.terms.release_next_empty_segment())
    }

    pub(crate) fn dismantle_some(&mut self) -> Option<usize> {
        (self.subs.dismantle_some())
            .or_else(|| self.by_key.dismantle_some())
            .or_else(|| self.filters.dismantle_some())
            .or_else(|| self.terms.dismantle_some())
    }

    pub(crate) fn find_matches<E: EventView + ?Sized>(&mut self, event: &E, out: &mut Vec<K>) {
        if self.filters.len() == 0 {
            return;
        }
        self.generation += 1;
        let generation = self.generation;

        for (name, value) in event.indexed_tags() {
            if let Some(term) = self.terms.find(Key::Tag(name, value))
                && self.terms.mark(term)
            {
                self.tags.push(term);
            }
        }
        let author = self.terms.find(Key::Author(event.pubkey()));
        let kind = event.kind();
        let single_valued = [
            self.terms.find(Key::Id(event.id())),
            author,
            self.terms.find(Key::Kind(kind)),
            self.terms.find(Key::Any),
        ];

        let bit = kinds::bit(kind);
        let mut matching = Matching {
            filters: &self.filters,
            subs: &mut self.subs,
            probe: Probe {
                created_at: event.created_at(),
                kind,
                author,
                tags: &self.tags,
                marks: self.terms.marks(),
            },
            generation,
            out,
        };
        let (only_tag, many_tags): (&[u32], &[u32]) = match self.tags.len() {
            1 => (&self.tags, &[]),
            _ => (&[], &self.tags),
        };
        for &term in single_valued.iter().flatten().chain(only_tag) {
            (self.terms.postings(term)).for_each_chunk(bit, |kinds, owners| {
                matching.check_chunk(bit, kinds, owners)
            });
        }
        for &term in many_tags {
            self.terms.postings(term).for_each(bit, |filter| {
                count_step();
                let last_seen = &mut self.last_seen_by_filter[filter as usize];
                if std::mem::replace(last_seen, generation) != generation {
                    matching.check(&matching.filters[filter]);
                }
            });
        }

        self.terms.unmark(&self.tags);
        self.tags.clear();
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        self.subs.heap_bytes()
            + self.by_key.heap_bytes()
            + self.filters.heap_bytes()
            + allocated(self.last_seen_by_filter.capacity() * size_of::<u64>())
            + self.heap_outside_slab
            + self.terms.heap_bytes()
            + allocated(self.tags.capacity() * size_of::<u32>())
            + allocated(self.dying.capacity() * size_of::<u32>())
    }

    pub(crate) fn free_bytes(&self) -> usize {
        self.vacant_bytes()
            + (self.tags.capacity() + self.dying.capacity()) * size_of::<u32>()
            + self.terms.free_mark_bytes()
    }

    pub(crate) fn is_worth_vacating(&self, tolerated_free_bytes: usize) -> bool {
        if self.subs.len() == 0 {
            return self.heap_bytes() > 0;
        }
        let vacant = self.vacant_bytes();
        vacant > tolerated_free_bytes
            && vacant > (self.heap_bytes() - self.terms.long_key_bytes()) / 2
    }

    fn vacant_bytes(&self) -> usize {
        let unseen = self.last_seen_by_filter.capacity() - self.filters.len();
        self.subs.free_bytes()
            + self.by_key.free_bytes()
            + self.filters.free_bytes()
            + unseen * size_of::<u64>()
            + self.terms.free_bytes()
    }
}

struct Matching<'a, K> {
    filters: &'a Slab<Listed<K>>,
    subs: &'a mut Slab<Sub<K>>,
    probe: Probe<'a>,
    generation: u64,
    out: &'a mut Vec<K>,
}

impl<K: Copy> Matching<'_, K> {
    #[inline]
    fn check_chunk(&mut self, bit: u32, kinds: &[u32], owners: &[Owner]) {
        let mut in_time = [None; CHUNK];
        let mut count = 0;
        for (kinds, owner) in kinds.iter().zip(owners) {
            if kinds & bit != 0 {
                count_step();
                let filter = &self.filters[owner.filter];
                in_time[count % CHUNK] = Some(filter);
                count += usize::from(filter.compiled.matches_time(&self.probe));
            }
        }
        for filter in in_time.iter().take(count).flatten() {
            self.check(filter);
        }
    }

    #[inline]
    fn check(&mut self, filter: &Listed<K>) {
        let compiled = &filter.compiled;
        if !compiled.matches_time(&self.probe) || !compiled.matches_kind(&self.probe) {
            return;
        }
        if let Some(key) = filter.key_of_only_filter {
            if compiled.matches_rest(&self.probe) {
                self.out.push(key);
            }
            return;
        }
        let sub = &mut self.subs[compiled.sub];
        if sub.matched_generation < self.generation && compiled.matches_rest(&self.probe) {
            sub.matched_generation = self.generation;
            self.out.push(sub.key);
        }
    }
}

#[cfg(test)]
impl<K: Copy + Eq> Part<K> {
    pub(crate) fn term_count(&self) -> usize {
        self.terms.len()
    }

    pub(crate) fn keys(&self) -> impl Iterator<Item = K> {
        (self.subs.iter())
            .filter(|(_, sub)| sub.is_live())
            .map(|(_, sub)| sub.key)
    }

    pub(crate) fn hidden_values(&self) -> usize {
        (self.subs.iter())
            .filter(|(_, sub)| !sub.is_live())
            .map(|(_, sub)| sub.size.values)
            .sum()
    }

    pub(crate) fn check(&self, key_hash: impl Fn(&K) -> u32, drafts: &[&Draft]) {
        let mut posted = Vec::new();
        let mut held = Vec::new();
        let count = |counts: &mut Vec<usize>, term: u32| {
            let term = term as usize;
            counts.resize(counts.len().max(term + 1), 0);
            counts[term] += 1;
        };
        for draft in drafts {
            draft
                .unposted()
                .iter()
                .for_each(|&term| count(&mut held, term));
        }
        let is_dying = |id| {
            self.dying.contains(&id) || self.clearing.is_some_and(|clearing| clearing.sub == id)
        };
        let (mut chained, mut live_filters) = (0, 0);
        let (mut live, mut counted, mut uncounted) = (0, 0, 0);
        for (sub_id, sub) in self.subs.iter() {
            let is_drafted = drafts.iter().any(|draft| draft.sub == sub_id);
            let states = [sub.is_live(), is_dying(sub_id), is_drafted];
            assert_eq!(states.iter().filter(|&&is| is).count(), 1, "{states:?}");
            if sub.is_live() {
                assert_eq!(self.find(key_hash(&sub.key), &sub.key), Some(sub_id));
                live += 1;
                live_filters += sub.size.filters as usize;
            }
            assert!(!is_dying(sub_id) || !sub.is_counted);
            assert!(!sub.is_live() || sub.is_counted);
            if sub.is_counted {
                counted += sub.size.weight();
            } else {
                uncounted += sub.size.weight();
            }
            let clearing = self.clearing.filter(|clearing| clearing.sub == sub_id);
            let mut id = clearing.map_or(sub.first_filter, |clearing| clearing.filter);
            let mut filters = 0;
            while id != NIL {
                let Listed {
                    compiled: filter,
                    key_of_only_filter,
                } = &self.filters[id];
                assert_eq!(filter.sub, sub_id);
                assert_eq!(
                    key_of_only_filter.as_ref() == Some(&sub.key),
                    sub.is_live() && sub.size.filters == 1
                );
                filters += 1;
                id = filter.next_in_sub;
            }
            assert!(!sub.is_live() || filters == sub.size.filters);
            chained += filters as usize;
        }
        let mut heap = 0;
        for (
            id,
            Listed {
                compiled: filter, ..
            },
        ) in self.filters.iter()
        {
            heap += filter.heap_bytes();
            let clearing = self.clearing.filter(|clearing| clearing.filter == id);
            let cleared = clearing.map_or(0, |clearing| clearing.values_done);
            let places = filter.places.as_slice();
            for (place, slot) in places.iter().zip(0..).skip(cleared) {
                if place.is_posted() {
                    let posting = self.terms.postings(place.term).get(place.pos).unwrap();
                    assert_eq!((posting.owner.filter, posting.owner.slot), (id, slot));
                    count(&mut posted, place.term);
                } else {
                    assert!(!self.subs[filter.sub].is_live());
                }
            }
            let ids = filter.rest.iter().flat_map(|rest| rest.ids());
            (ids.skip(cleared.saturating_sub(places.len())))
                .for_each(|&term| count(&mut held, term));
        }
        assert_eq!(self.len(), live);
        assert_eq!(self.live_filters, live_filters);
        assert_eq!(self.counted_weight, counted);
        assert_eq!(self.uncounted_weight, uncounted);
        assert_eq!(chained, self.filters.len());
        assert!(self.last_seen_by_filter.len() >= self.filters.len());
        assert_eq!(self.heap_outside_slab, heap);
        assert!(self.free_bytes() <= self.heap_bytes());
        self.terms.check(&posted, &held);
    }
}
