#![forbid(unsafe_code)]

mod filter;
mod kinds;
mod postings;
mod slab;
mod table;
mod terms;
#[cfg(test)]
mod tests;

use std::{
    fmt,
    hash::{BuildHasher, Hash, RandomState},
};

use sabotenic_proto::{EventView, Filter};

use crate::{
    filter::{Compiled, Probe},
    slab::{NIL, Slab},
    table::IdTable,
    terms::{Key, Terms},
};

#[derive(Debug)]
struct Sub<K> {
    key: K,
    matched_generation: u64,
    first_filter: u32,
}

pub struct SubIndex<K> {
    subs: Slab<Sub<K>>,
    by_key: IdTable,
    secret_seeded_hasher: RandomState,
    filters: Slab<Compiled>,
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
            secret_seeded_hasher: RandomState::new(),
            filters: Slab::new(),
            heap_outside_slab: 0,
            terms: Terms::new(),
            generation: 0,
            tags: Vec::new(),
        }
    }

    pub fn insert(&mut self, key: K, filters: &[Filter]) -> bool {
        let hash = self.key_hash(&key);
        let (sub, replaced) = match self.find(hash, &key) {
            Some(sub) => (sub, true),
            None => {
                let sub = self.subs.insert(Sub {
                    key,
                    matched_generation: 0,
                    first_filter: NIL,
                });
                self.by_key.insert(hash, sub);
                (sub, false)
            }
        };
        let replaced_filters = std::mem::replace(&mut self.subs[sub].first_filter, NIL);
        for filter in filters.iter().filter(|filter| !filter.is_empty_set()) {
            self.add_filter(sub, filter);
        }
        self.remove_filters(replaced_filters);
        replaced
    }

    pub fn remove(&mut self, key: &K) -> bool {
        let hash = self.key_hash(key);
        let Some(id) = self.find(hash, key) else {
            return false;
        };
        self.by_key.remove(hash, id);
        let sub = self.subs.remove(id);
        self.remove_filters(sub.first_filter);
        true
    }

    pub fn contains(&self, key: &K) -> bool {
        self.find(self.key_hash(key), key).is_some()
    }

    pub fn find_matches<E: EventView + ?Sized>(&mut self, event: &E, out: &mut Vec<K>) {
        if self.filters.len() == 0 {
            return;
        }
        self.generation += 1;
        let generation = self.generation;

        self.tags.clear();
        for (name, value) in event.indexed_tags() {
            if let Some(term) = self.terms.find(Key::Tag(name, value))
                && self.terms.mark(term, generation)
            {
                self.tags.push(term);
            }
        }
        let author = self.terms.find(Key::Author(event.pubkey()));
        let kind = event.kind();
        let others = [
            self.terms.find(Key::Id(event.id())),
            author,
            self.terms.find(Key::Kind(kind)),
            self.terms.find(Key::Any),
        ];

        let Self {
            subs,
            filters,
            terms,
            tags,
            ..
        } = self;
        let terms = &*terms;
        let probe = Probe {
            created_at: event.created_at(),
            kind,
            author,
            tags,
            generation,
        };
        let bit = kinds::bit(kind);
        for term in others.into_iter().flatten().chain(tags.iter().copied()) {
            terms.postings(term).for_each(bit, |id| {
                let filter = &mut filters[id];
                if std::mem::replace(&mut filter.seen_generation, generation) == generation
                    || !filter.matches_scalars(&probe)
                {
                    return;
                }
                let sub = &mut subs[filter.sub];
                if sub.matched_generation != generation && filter.matches_rest(&probe, terms) {
                    sub.matched_generation = generation;
                    out.push(sub.key);
                }
            });
        }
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
            + self.heap_outside_slab
            + self.terms.heap_bytes()
            + self.tags.capacity() * size_of::<u32>()
    }

    fn key_hash(&self, key: &K) -> u32 {
        (self.secret_seeded_hasher.hash_one(key) >> 32) as u32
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
        if self.is_empty() {
            self.tags = Vec::new();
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
