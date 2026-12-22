#![forbid(unsafe_code)]

mod cost;
mod filter;
mod hash;
mod kinds;
mod marks;
mod memory;
mod part;
mod postings;
mod slab;
mod table;
mod terms;
#[cfg(test)]
mod tests;

use std::{fmt, hash::Hash};

use sabotenic_proto::{EventView, Filter};

pub use crate::filter::count_values;

use crate::{hash::SecretSeeded, part::Part};

const TOLERATED_FREE_BYTES: usize = 64 * 1024;
const STEPS_PER_CHANGE: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Inserted {
    pub values: usize,
    pub replaced_values: Option<usize>,
}

pub struct SubIndex<K> {
    hashing: SecretSeeded,
    current: Part<K>,
    vacating: Option<Vacating<K>>,
    steps_owed: isize,
    tolerated_free_bytes: usize,
}

struct Vacating<K> {
    part: Part<K>,
    next_sub: u32,
}

impl<K> SubIndex<K> {
    fn parts(&self) -> impl Iterator<Item = &Part<K>> {
        let vacating = self.vacating.as_ref().map(|vacating| &vacating.part);
        std::iter::once(&self.current).chain(vacating)
    }

    fn sub_count(&self) -> usize {
        self.parts().map(Part::len).sum()
    }
}

impl<K: Copy + Eq + Hash> SubIndex<K> {
    pub fn new() -> Self {
        Self {
            hashing: SecretSeeded::new(),
            current: Part::new(SecretSeeded::new()),
            vacating: None,
            steps_owed: 0,
            tolerated_free_bytes: TOLERATED_FREE_BYTES,
        }
    }

    pub fn insert(&mut self, key: K, filters: &[Filter]) -> Inserted {
        let hash = self.hashing.hash_one(&key);
        let values = count_values(filters);
        let replaced_here = self.current.insert(hash, key, values, filters);
        let replaced_values = replaced_here.or_else(|| self.remove_from_vacating(hash, &key));
        self.compact(work_of(values) + replaced_values.map_or(0, work_of));
        Inserted {
            values,
            replaced_values,
        }
    }

    pub fn remove(&mut self, key: &K) -> Option<usize> {
        let hash = self.hashing.hash_one(key);
        let removed_here = self.current.remove(hash, key);
        let values = removed_here.or_else(|| self.remove_from_vacating(hash, key))?;
        self.compact(work_of(values));
        Some(values)
    }

    pub fn values_of(&self, key: &K) -> Option<usize> {
        let hash = self.hashing.hash_one(key);
        self.parts().find_map(|part| part.values_of(hash, key))
    }

    pub fn contains(&self, key: &K) -> bool {
        self.values_of(key).is_some()
    }

    pub fn find_matches<E: EventView + ?Sized>(&mut self, event: &E, out: &mut Vec<K>) {
        self.current.find_matches(event, out);
        if let Some(vacating) = &mut self.vacating {
            vacating.part.find_matches(event, out);
        }
    }

    pub fn len(&self) -> usize {
        self.sub_count()
    }

    pub fn is_empty(&self) -> bool {
        self.sub_count() == 0
    }

    pub fn filter_count(&self) -> usize {
        self.parts().map(Part::filter_count).sum()
    }

    pub fn memory_usage(&self) -> usize {
        size_of::<Self>() + self.parts().map(Part::heap_bytes).sum::<usize>()
    }

    pub fn memory_in_use(&self) -> usize {
        self.memory_usage() - self.parts().map(Part::free_bytes).sum::<usize>()
    }

    fn remove_from_vacating(&mut self, hash: u32, key: &K) -> Option<usize> {
        self.vacating.as_mut()?.part.remove(hash, key)
    }

    fn compact(&mut self, changed: usize) {
        if self.is_empty() {
            self.current = Part::new(self.current.terms_hashing().clone());
            self.vacating = None;
            self.steps_owed = 0;
            return;
        }
        let steps = changed.saturating_mul(STEPS_PER_CHANGE);
        self.steps_owed = self.steps_owed.saturating_add_unsigned(steps);
        while self.steps_owed > 0 {
            if self.vacating.is_none() && self.current.is_sparse(self.tolerated_free_bytes) {
                self.start_vacating();
            }
            let Some(vacating) = &mut self.vacating else {
                self.steps_owed = 0;
                return;
            };
            if let Some((id, key)) = vacating.part.first_sub_from(vacating.next_sub) {
                let hash = self.hashing.hash_one(&key);
                vacating.next_sub = id + 1;
                let values = self.current.take_over(&mut vacating.part, hash, id);
                self.steps_owed = self.steps_owed.saturating_sub_unsigned(work_of(values));
            } else if let Some(steps) = vacating.part.dismantle_some() {
                self.steps_owed = self.steps_owed.saturating_sub_unsigned(steps);
            } else {
                self.vacating = None;
            }
        }
    }

    fn start_vacating(&mut self) {
        let roomy = Part::with_room_for(&self.current);
        self.vacating = Some(Vacating {
            part: std::mem::replace(&mut self.current, roomy),
            next_sub: 0,
        });
    }
}

fn work_of(values: usize) -> usize {
    values.saturating_add(1)
}

impl<K: Copy + Eq + Hash> Default for SubIndex<K> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K> fmt::Debug for SubIndex<K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SubIndex")
            .field("subs", &self.sub_count())
            .field(
                "filters",
                &self.parts().map(Part::filter_count).sum::<usize>(),
            )
            .finish_non_exhaustive()
    }
}
