#![forbid(unsafe_code)]

mod cost;
mod filter;
mod hash;
mod kinds;
mod marks;
mod memory;
mod postings;
mod slab;
mod table;
mod terms;
#[cfg(test)]
mod tests;

use std::{fmt, hash::Hash};

use sabotenic_proto::{EventView, Filter};

pub use crate::filter::count_values;

use crate::{
    cost::count_step,
    filter::{Compiled, Probe},
    hash::SecretSeeded,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Inserted {
    pub values: usize,
    pub replaced_values: Option<usize>,
}

pub struct SubIndex<K> {
    subs: Slab<Sub<K>>,
    by_key: IdTable,
    hashing: SecretSeeded,
    filters: Slab<Compiled>,
    last_seen_by_filter: Vec<u64>,
    heap_outside_slab: usize,
    terms: Terms,
    generation: u64,
    tags: Vec<u32>,
}

impl<K: Copy + Eq + Hash> SubIndex<K> {
    pub fn new() -> Self {
        Self {
            subs: Slab::new(),
            by_key: IdTable::default(),
            hashing: SecretSeeded::new(),
            filters: Slab::new(),
            last_seen_by_filter: Vec::new(),
            heap_outside_slab: 0,
            terms: Terms::new(),
            generation: 0,
            tags: Vec::new(),
        }
    }

    pub fn insert(&mut self, key: K, filters: &[Filter]) -> Inserted {
        let hash = self.hashing.hash_one(&key);
        let values = count_values(filters);
        let (id, replaced_values) = match self.find(hash, &key) {
            Some(id) => {
                let replaced = std::mem::replace(&mut self.subs[id].values, values);
                (id, Some(replaced))
            }
            None => {
                let id = self.subs.insert(Sub {
                    key,
                    matched_generation: 0,
                    first_filter: NIL,
                    values,
                });
                self.by_key.insert(hash, id);
                (id, None)
            }
        };
        let replaced_filters = std::mem::replace(&mut self.subs[id].first_filter, NIL);
        for filter in filters.iter().filter(|filter| !filter.is_empty_set()) {
            self.add_filter(id, filter);
        }
        self.remove_filters(replaced_filters);
        Inserted {
            values,
            replaced_values,
        }
    }

    pub fn remove(&mut self, key: &K) -> Option<usize> {
        let hash = self.hashing.hash_one(key);
        let id = self.find(hash, key)?;
        self.by_key.remove(hash, id);
        let sub = self.subs.remove(id);
        self.remove_filters(sub.first_filter);
        Some(sub.values)
    }

    pub fn values_of(&self, key: &K) -> Option<usize> {
        let id = self.find(self.hashing.hash_one(key), key)?;
        Some(self.subs[id].values)
    }

    pub fn contains(&self, key: &K) -> bool {
        self.find(self.hashing.hash_one(key), key).is_some()
    }

    pub fn find_matches<E: EventView + ?Sized>(&mut self, event: &E, out: &mut Vec<K>) {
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

    pub fn len(&self) -> usize {
        self.subs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.subs.len() == 0
    }

    pub fn filter_count(&self) -> usize {
        self.filters.len()
    }

    pub fn memory_usage(&self) -> usize {
        size_of::<Self>()
            + self.subs.heap_bytes()
            + self.by_key.heap_bytes()
            + self.filters.heap_bytes()
            + allocated(self.last_seen_by_filter.capacity() * size_of::<u64>())
            + self.heap_outside_slab
            + self.terms.heap_bytes()
            + allocated(self.tags.capacity() * size_of::<u32>())
    }

    fn find(&self, hash: u32, key: &K) -> Option<u32> {
        self.by_key.find(hash, |id| self.subs[id].key == *key)
    }

    fn add_filter(&mut self, sub: u32, filter: &Filter) {
        let id = self.filters.next_id();
        let mut compiled = Compiled::new(&mut self.terms, id, sub, filter);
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
        if self.filters.len() == 0 {
            self.last_seen_by_filter = Vec::new();
            self.tags = Vec::new();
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

impl<K: Copy + Eq + Hash> Default for SubIndex<K> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K> fmt::Debug for SubIndex<K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SubIndex")
            .field("subs", &self.subs.len())
            .field("filters", &self.filters.len())
            .finish_non_exhaustive()
    }
}
