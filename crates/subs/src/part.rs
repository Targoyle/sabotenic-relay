use sabotenic_proto::{EventView, Filter};

use crate::{
    cost::count_step,
    filter::{Compiled, Probe},
    hash::SecretSeeded,
    kinds,
    memory::allocated,
    slab::{NIL, Slab},
    table::IdTable,
    terms::{Key, Terms},
};

#[derive(Debug)]
struct Sub<K> {
    key: K,
    matched_generation: u64,
    first_filter: u32,
    values: usize,
}

pub(crate) struct Part<K> {
    subs: Slab<Sub<K>>,
    by_key: IdTable,
    filters: Slab<Compiled>,
    last_seen_by_filter: Vec<u64>,
    heap_outside_slab: usize,
    terms: Terms,
    generation: u64,
    tags: Vec<u32>,
}

impl<K> Part<K> {
    pub(crate) fn len(&self) -> usize {
        self.subs.len()
    }

    pub(crate) fn filter_count(&self) -> usize {
        self.filters.len()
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
        }
    }

    pub(crate) fn with_room_for(other: &Self) -> Self {
        Self {
            subs: Slab::with_capacity(other.subs.len()),
            by_key: IdTable::with_capacity(other.by_key.len()),
            filters: Slab::with_capacity(other.filters.len()),

            terms: Terms::with_room_for(&other.terms),
            ..Self::new(other.terms.hashing.clone())
        }
    }

    pub(crate) fn terms_hashing(&self) -> &SecretSeeded {
        &self.terms.hashing
    }

    pub(crate) fn insert(
        &mut self,
        hash: u32,
        key: K,
        values: usize,
        filters: &[Filter],
    ) -> Option<usize> {
        let (id, replaced_values) = match self.find(hash, &key) {
            Some(id) => {
                let replaced = std::mem::replace(&mut self.subs[id].values, values);
                (id, Some(replaced))
            }
            None => (self.add_sub(hash, key, values), None),
        };
        let replaced_filters = std::mem::replace(&mut self.subs[id].first_filter, NIL);
        for filter in filters.iter().filter(|filter| !filter.is_empty_set()) {
            self.add_filter(id, |terms, filter_id| {
                Compiled::new(terms, filter_id, id, filter)
            });
        }
        self.remove_filters(replaced_filters);
        replaced_values
    }

    pub(crate) fn remove(&mut self, hash: u32, key: &K) -> Option<usize> {
        let id = self.find(hash, key)?;
        Some(self.remove_sub(hash, id))
    }

    pub(crate) fn take_over(&mut self, from: &mut Self, hash: u32, from_id: u32) -> usize {
        let sub = &from.subs[from_id];
        let id = self.add_sub(hash, sub.key, sub.values);
        let mut next = sub.first_filter;
        while next != NIL {
            let filter = &from.filters[next];
            self.add_filter(id, |terms, filter_id| {
                filter.copy_to(terms, &from.terms, filter_id, id)
            });
            next = filter.next_in_sub;
        }
        from.remove_sub(hash, from_id)
    }

    pub(crate) fn dismantle_some(&mut self) -> Option<usize> {
        (self.subs.dismantle_some())
            .or_else(|| self.by_key.dismantle_some())
            .or_else(|| self.filters.dismantle_some())
            .or_else(|| self.terms.dismantle_some())
    }

    pub(crate) fn first_sub_from(&self, start: u32) -> Option<(u32, K)> {
        let id = self.subs.first_used_from(start)?;
        Some((id, self.subs[id].key))
    }

    pub(crate) fn values_of(&self, hash: u32, key: &K) -> Option<usize> {
        let id = self.find(hash, key)?;
        Some(self.subs[id].values)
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
            self.terms.postings(term).for_each(bit, |filter| {
                count_step();
                matching.check(filter);
            });
        }
        for &term in many_tags {
            self.terms.postings(term).for_each(bit, |filter| {
                count_step();
                let last_seen = &mut self.last_seen_by_filter[filter as usize];
                if std::mem::replace(last_seen, generation) != generation {
                    matching.check(filter);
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
    }

    pub(crate) fn free_bytes(&self) -> usize {
        self.vacant_bytes() + self.tags.capacity() * size_of::<u32>()
    }

    pub(crate) fn is_sparse(&self, tolerated_free_bytes: usize) -> bool {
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

    fn find(&self, hash: u32, key: &K) -> Option<u32> {
        self.by_key.find(hash, |id| self.subs[id].key == *key)
    }

    fn add_sub(&mut self, hash: u32, key: K, values: usize) -> u32 {
        let id = self.subs.insert(Sub {
            key,
            matched_generation: 0,
            first_filter: NIL,
            values,
        });
        self.by_key.insert(hash, id);
        id
    }

    fn remove_sub(&mut self, hash: u32, id: u32) -> usize {
        self.by_key.remove(hash, id);
        let sub = self.subs.remove(id);
        self.remove_filters(sub.first_filter);
        sub.values
    }

    fn add_filter(&mut self, sub: u32, compile: impl FnOnce(&mut Terms, u32) -> Compiled) {
        let id = self.filters.next_id();
        let mut compiled = compile(&mut self.terms, id);
        let first = &mut self.subs[sub].first_filter;
        compiled.next_in_sub = std::mem::replace(first, id);
        self.heap_outside_slab += compiled.heap_bytes();
        let inserted = self.filters.insert(compiled);
        debug_assert_eq!(inserted, id);
        if id as usize >= self.last_seen_by_filter.len() {
            self.last_seen_by_filter.resize(id as usize + 1, 0);
        }
    }

    fn remove_filters(&mut self, first: u32) {
        let mut id = first;
        while id != NIL {
            let filter = self.filters.remove(id);
            self.heap_outside_slab -= filter.heap_bytes();
            for place in filter.places.as_slice() {
                if let Some(moved) = self.terms.unpost(place.term, place.pos) {
                    let places = self.filters[moved.filter].places.as_mut_slice();
                    places[moved.slot as usize].pos = place.pos;
                }
            }
            filter.release_rest(&mut self.terms);
            id = filter.next_in_sub;
        }
    }
}

struct Matching<'a, K> {
    filters: &'a Slab<Compiled>,
    subs: &'a mut Slab<Sub<K>>,
    probe: Probe<'a>,
    generation: u64,
    out: &'a mut Vec<K>,
}

impl<K: Copy> Matching<'_, K> {
    #[inline]
    fn check(&mut self, id: u32) {
        let filter = &self.filters[id];
        if !filter.matches_scalars(&self.probe) {
            return;
        }
        let sub = &mut self.subs[filter.sub];
        if sub.matched_generation != self.generation && filter.matches_rest(&self.probe) {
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
        self.subs.iter().map(|(_, sub)| sub.key)
    }

    pub(crate) fn check(&self, key_hash: impl Fn(&K) -> u32) {
        let mut posted = Vec::new();
        let mut held = Vec::new();
        let count = |counts: &mut Vec<usize>, term: u32| {
            let term = term as usize;
            counts.resize(counts.len().max(term + 1), 0);
            counts[term] += 1;
        };
        let mut chained = 0;
        for (sub_id, sub) in self.subs.iter() {
            assert_eq!(self.find(key_hash(&sub.key), &sub.key), Some(sub_id));
            let mut id = sub.first_filter;
            while id != NIL {
                let filter = &self.filters[id];
                assert_eq!(filter.sub, sub_id);
                chained += 1;
                id = filter.next_in_sub;
            }
        }
        let mut heap = 0;
        for (id, filter) in self.filters.iter() {
            heap += filter.heap_bytes();
            for (place, slot) in filter.places.as_slice().iter().zip(0..) {
                let posting = self.terms.postings(place.term).get(place.pos).unwrap();
                assert_eq!((posting.owner.filter, posting.owner.slot), (id, slot));
                count(&mut posted, place.term);
            }
            filter.rest_ids().for_each(|&term| count(&mut held, term));
        }
        assert_eq!(self.by_key.len(), self.subs.len());
        assert_eq!(chained, self.filters.len());
        assert!(self.last_seen_by_filter.len() >= self.filters.len());
        assert_eq!(self.heap_outside_slab, heap);
        assert!(self.free_bytes() <= self.heap_bytes());
        self.terms.check(&posted, &held);
    }
}
