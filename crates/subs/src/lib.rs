#![forbid(unsafe_code)]

mod cost;
mod draft;
mod filter;
mod hash;
mod kinds;
mod marks;
mod memory;
mod part;
mod postings;
mod segmented;
mod size;
mod slab;
mod steps;
mod table;
mod terms;
#[cfg(test)]
mod tests;

use std::{
    fmt,
    hash::{Hash, RandomState},
};

use hashbrown::HashMap;
use sabotenic_proto::{EventView, Filter};

pub use crate::size::{count_values, estimate_memory};

use crate::{
    cost::count_copies,
    draft::Draft,
    filter::Source,
    hash::SecretSeeded,
    memory::{allocated, table_bytes_per_entry},
    part::{Part, Scan},
    size::Size,
    slab::NIL,
    steps::Steps,
};

const TOLERATED_TIMES_IN_USE: usize = 3;
const MOST_STEPS_OWED_PER_VALUE: usize = 6;
const STEPS_AHEAD_PER_INSERTED_VALUE: usize = 2;
const FEWEST_STEPS_PER_SLICE: usize = 2;
const MOST_TIMES_ROOM_FOR_INSERTIONS: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Inserted {
    pub values: usize,
    pub replaced_values: Option<usize>,
}

pub struct SubIndex<K> {
    hashing: SecretSeeded,
    current: Part<K>,
    vacating: Option<Vacating<K>>,
    insertions: HashMap<K, Insertion, RandomState>,
    insertions_heap_bytes: usize,
    restarted_insertions: usize,
    is_tidy: bool,
    pace: Pace,
}

#[derive(Debug, Clone, Copy)]
struct Pace {
    tolerated_free_bytes: usize,
    tolerated_backlog_bytes: usize,
    steps_per_call: usize,
}

impl Pace {
    const USUAL: Self = Self {
        tolerated_free_bytes: 64 * 1024,
        tolerated_backlog_bytes: 4 * 1024 * 1024,
        steps_per_call: 32,
    };
    const LEFT_TO_CALLER: Self = Self {
        tolerated_backlog_bytes: usize::MAX,
        steps_per_call: 0,
        ..Self::USUAL
    };
}

struct Vacating<K> {
    part: Part<K>,
    next_sub: u32,
    moving: Option<Moving>,
}

struct Moving {
    from_sub: u32,
    next_filter: u32,
    draft: Draft,
}

struct Insertion {
    size: Size,
    next_filter: usize,
    compiled_filters: u32,
    draft: Draft,
    is_restarted: bool,
}

impl Insertion {
    fn new(size: Size, sub: u32) -> Self {
        Self {
            size,
            next_filter: 0,
            compiled_filters: 0,
            draft: Draft::new(sub),
            is_restarted: false,
        }
    }

    fn restart(&mut self, sub: u32) -> Draft {
        let restarted = Self {
            is_restarted: true,
            ..Self::new(self.size, sub)
        };
        std::mem::replace(self, restarted).draft
    }

    fn is_complete(&self) -> bool {
        self.compiled_filters == self.size.filters && !self.draft.is_compiling()
    }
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
            insertions: HashMap::default(),
            insertions_heap_bytes: 0,
            restarted_insertions: 0,
            is_tidy: true,
            pace: Pace::USUAL,
        }
    }

    pub fn tidied_by_caller() -> Self {
        Self {
            pace: Pace::LEFT_TO_CALLER,
            ..Self::new()
        }
    }

    pub fn insert(&mut self, key: K, filters: &[Filter]) -> Inserted {
        self.cancel_insertion(&key);
        if !self.is_tidy {
            let ahead = work_of(count_values(filters));
            self.tidy(ahead.saturating_mul(STEPS_AHEAD_PER_INSERTED_VALUE));
        }
        let mut insertion = self.start_insertion(key, filters);
        self.continue_insertion(&mut insertion, filters, &mut Steps::unlimited());
        let inserted = self.finish_insertion(key, insertion);
        let replaced = inserted.replaced_values.map_or(0, work_of);
        self.tidy_along(work_of(inserted.values).saturating_add(replaced));
        inserted
    }

    pub fn insert_some(&mut self, key: K, filters: &[Filter], steps: usize) -> Option<Inserted> {
        let steps = steps.max(FEWEST_STEPS_PER_SLICE);
        let ahead = if self.is_tidy { 0 } else { steps / 2 };
        self.tidy(ahead);
        let mut insertion =
            (self.take_insertion(&key)).unwrap_or_else(|| self.start_insertion(key, filters));
        if self.continue_insertion(&mut insertion, filters, &mut Steps::new(steps - ahead)) {
            if insertion.is_complete() {
                return Some(self.finish_insertion(key, insertion));
            }
            self.discard(insertion.draft);
            insertion = self.start_insertion(key, filters);
        }
        self.keep_insertion(key, insertion);
        None
    }

    pub fn remove(&mut self, key: &K) -> Option<usize> {
        self.cancel_insertion(key);
        let removed = self.withdraw(self.hashing.hash_one(key), key);
        self.tidy_along(removed.map_or(0, work_of));
        removed
    }

    pub fn tidy(&mut self, steps: usize) -> bool {
        self.tidy_some(&mut Steps::new(steps));
        !self.is_tidy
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
        self.tidy_along(0);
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
        let moving = self.vacating.as_ref().and_then(|v| v.moving.as_ref());
        size_of::<Self>()
            + self.parts().map(Part::heap_bytes).sum::<usize>()
            + moving.map_or(0, |moving| moving.draft.heap_bytes())
            + allocated(self.insertions.allocation_size())
            + self.insertions_heap_bytes
    }

    pub fn memory_in_use(&self) -> usize {
        let free_in_parts: usize = self.parts().map(Part::free_bytes).sum();
        let free_for_insertions =
            (self.insertions.allocation_size()).saturating_sub(self.bytes_of_started_insertions());
        self.memory_usage() - free_in_parts - free_for_insertions
    }

    fn bytes_of_started_insertions(&self) -> usize {
        self.insertions.len() * table_bytes_per_entry::<(K, Insertion)>()
    }

    fn memory_of_live_subs(&self) -> usize {
        let occupied = self.memory_in_use();
        let uncounted: usize = self.parts().map(Part::uncounted_weight).sum();
        if uncounted == 0 {
            return occupied;
        }
        let counted: usize = self.parts().map(Part::counted_weight).sum();
        let heap = (occupied - size_of::<Self>()) as u128;
        let share = heap * counted as u128 / (counted as u128 + uncounted as u128);
        size_of::<Self>() + share as usize
    }

    fn start_insertion(&mut self, key: K, filters: &[Filter]) -> Insertion {
        let size = Size::of(filters);
        Insertion::new(size, self.current.add_hidden_sub(key, size, true))
    }

    fn continue_insertion(
        &mut self,
        insertion: &mut Insertion,
        filters: &[Filter],
        steps: &mut Steps,
    ) -> bool {
        while let Some(filter) = filters.get(insertion.next_filter) {
            if insertion.draft.is_compiling() || !filter.is_empty_set() {
                let source = Source::New(filter);
                if !(insertion.draft).compile_some(&mut self.current, source, steps) {
                    return false;
                }
                insertion.compiled_filters += 1;
            }
            insertion.next_filter += 1;
        }
        true
    }

    fn finish_insertion(&mut self, key: K, insertion: Insertion) -> Inserted {
        let hash = self.hashing.hash_one(&key);
        let replaced_values = self.withdraw(hash, &key);
        self.current.publish(hash, insertion.draft.sub);
        self.is_tidy &= !insertion.is_restarted;
        Inserted {
            values: insertion.size.values,
            replaced_values,
        }
    }

    fn keep_insertion(&mut self, key: K, insertion: Insertion) {
        self.insertions_heap_bytes += insertion.draft.heap_bytes();
        self.restarted_insertions += usize::from(insertion.is_restarted);
        self.insertions.insert(key, insertion);
    }

    fn take_insertion(&mut self, key: &K) -> Option<Insertion> {
        if self.insertions.is_empty() {
            return None;
        }
        let insertion = self.insertions.remove(key)?;
        self.insertions_heap_bytes -= insertion.draft.heap_bytes();
        self.restarted_insertions -= usize::from(insertion.is_restarted);
        self.return_room_for_insertions();
        Some(insertion)
    }

    fn return_room_for_insertions(&mut self) {
        let most = MOST_TIMES_ROOM_FOR_INSERTIONS * self.bytes_of_started_insertions();
        if self.insertions.is_empty() {
            self.insertions = HashMap::default();
        } else if self.insertions.allocation_size() > most {
            count_copies(self.insertions.len());
            self.insertions.shrink_to(self.insertions.len());
        }
    }

    fn cancel_insertion(&mut self, key: &K) {
        if let Some(insertion) = self.take_insertion(key) {
            self.discard(insertion.draft);
        }
    }

    fn discard(&mut self, draft: Draft) {
        self.current.discard(draft);
        self.is_tidy = false;
    }

    fn withdraw(&mut self, hash: u32, key: &K) -> Option<usize> {
        let size = if let Some(id) = self.current.find(hash, key) {
            self.current.withdraw(hash, id)
        } else {
            let vacating = self.vacating.as_mut()?;
            let id = vacating.part.find(hash, key)?;
            if let Some(moving) = vacating.moving.take_if(|moving| moving.from_sub == id) {
                self.current.discard(moving.draft);
            }
            vacating.part.withdraw(hash, id)
        };
        self.is_tidy = false;
        Some(size.values)
    }

    #[inline]
    fn tidy_along(&mut self, changed_values: usize) {
        if self.is_tidy {
            return;
        }
        let owed = changed_values.saturating_mul(self.steps_owed_per_value());
        self.tidy_some(&mut Steps::new(
            owed.saturating_add(self.pace.steps_per_call),
        ));
    }

    fn steps_owed_per_value(&self) -> usize {
        let above_tolerated =
            (self.memory_usage()).saturating_sub(self.pace.tolerated_backlog_bytes);
        let times_in_use = above_tolerated / self.memory_of_live_subs();
        if times_in_use < TOLERATED_TIMES_IN_USE {
            0
        } else {
            times_in_use.min(MOST_STEPS_OWED_PER_VALUE)
        }
    }

    fn tidy_some(&mut self, steps: &mut Steps) {
        while steps.are_left() && !self.is_tidy {
            if self.current.has_dying_subs() {
                self.current.clear_some(steps);
            } else if let Some(vacating) = &mut self.vacating {
                if vacating.part.has_dying_subs() {
                    vacating.part.clear_some(steps);
                } else if let Some(taken) = vacating.part.release_next_empty_segment() {
                    steps.spend(taken);
                } else if vacating.move_some(&mut self.current, &self.hashing, steps) {
                    continue;
                } else if let Some(taken) = vacating.part.dismantle_some() {
                    steps.spend(taken);
                } else {
                    self.vacating = None;
                }
            } else if self.restarted_insertions == 0
                && (self.current).is_worth_vacating(self.pace.tolerated_free_bytes)
            {
                self.start_vacating();
            } else {
                self.is_tidy = true;
            }
        }
    }

    fn start_vacating(&mut self) {
        let roomy = Part::new(self.current.terms_hashing().clone());
        let mut part = std::mem::replace(&mut self.current, roomy);
        for (key, insertion) in &mut self.insertions {
            let sub = self.current.add_hidden_sub(*key, insertion.size, true);
            part.discard(insertion.restart(sub));
        }
        self.insertions_heap_bytes = 0;
        self.restarted_insertions = self.insertions.len();
        self.vacating = Some(Vacating {
            part,
            next_sub: 0,
            moving: None,
        });
    }
}

impl<K: Copy + Eq + Hash> Vacating<K> {
    fn move_some(&mut self, to: &mut Part<K>, hashing: &SecretSeeded, steps: &mut Steps) -> bool {
        while steps.are_left() {
            let Some(mut moving) = self.moving.take() else {
                match self.part.next_live_sub(self.next_sub, steps) {
                    Scan::Found(id) => {
                        let sub = &self.part.subs[id];
                        self.next_sub = id + 1;
                        self.moving = Some(Moving {
                            from_sub: id,
                            next_filter: sub.first_filter,
                            draft: Draft::new(to.add_hidden_sub(sub.key, sub.size, false)),
                        });
                    }
                    Scan::NotYet(id) => self.next_sub = id,
                    Scan::End => return false,
                }
                continue;
            };
            if moving.next_filter == NIL {
                let hash = hashing.hash_one(&self.part.subs[moving.from_sub].key);
                self.part.withdraw(hash, moving.from_sub);
                to.publish(hash, moving.draft.sub);
                steps.spend(1);
                return true;
            }
            let filter = &self.part.filters[moving.next_filter].compiled;
            let source = Source::Moved(filter, &self.part.terms);
            if moving.draft.compile_some(to, source, steps) {
                moving.next_filter = filter.next_in_sub;
            }
            self.moving = Some(moving);
        }
        true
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
