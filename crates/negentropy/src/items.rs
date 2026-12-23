use std::ops::Range;

use crate::{
    Id,
    cost::count_items_read,
    error::AddError,
    fingerprint::{Fingerprint, IdSum},
    point::Point,
};

pub(crate) const SUM_INTERVAL: usize = 64;

const FIRST_CAPACITY: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Record<T> {
    created_at: T,
    id: Id,
}

#[derive(Debug)]
pub struct ItemSetBuilder {
    max_items: usize,
    before_2106: Vec<Record<u32>>,
    after_2106: Vec<Record<u64>>,
}

impl ItemSetBuilder {
    pub fn new(max_items: usize) -> Self {
        Self {
            max_items,
            before_2106: Vec::new(),
            after_2106: Vec::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.before_2106.len() + self.after_2106.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn memory_usage(&self) -> usize {
        allocated(&self.before_2106) + allocated(&self.after_2106)
    }

    pub fn add(&mut self, created_at: u64, id: Id) -> Result<(), AddError> {
        if created_at == Point::INFINITY.created_at {
            return Err(AddError::ReservedTimestamp(created_at));
        }
        let room = self.max_items.saturating_sub(self.len());
        if room == 0 {
            return Err(AddError::Full {
                max: self.max_items,
            });
        }
        match u32::try_from(created_at) {
            Ok(created_at) => push_within(&mut self.before_2106, Record { created_at, id }, room),
            Err(_) => push_within(&mut self.after_2106, Record { created_at, id }, room),
        }
        Ok(())
    }

    pub fn build(self) -> ItemSet {
        let mut set = ItemSet {
            before_2106: sorted_without_duplicates(self.before_2106),
            after_2106: sorted_without_duplicates(self.after_2106),
            sums: Vec::new(),
        };
        set.sums = set.sums_at_intervals();
        set
    }
}

fn allocated<T>(items: &Vec<T>) -> usize {
    items.capacity() * size_of::<T>()
}

fn push_within<T>(records: &mut Vec<T>, record: T, room: usize) {
    if records.len() == records.capacity() {
        records.reserve_exact(records.len().max(FIRST_CAPACITY).min(room));
    }
    records.push(record);
}

fn sorted_without_duplicates<T: Copy + Ord>(mut records: Vec<Record<T>>) -> Vec<Record<T>> {
    if records.is_sorted_by(|a, b| a.created_at >= b.created_at) {
        records.reverse();
    }
    if records.is_sorted_by(|a, b| a.created_at <= b.created_at) {
        for simultaneous in records.chunk_by_mut(|a, b| a.created_at == b.created_at) {
            simultaneous.sort_unstable();
        }
    } else {
        records.sort_unstable();
    }
    records.dedup();
    records.shrink_to_fit();
    records
}

#[derive(Debug)]
pub struct ItemSet {
    before_2106: Vec<Record<u32>>,
    after_2106: Vec<Record<u64>>,
    sums: Vec<IdSum>,
}

impl ItemSet {
    pub fn len(&self) -> usize {
        self.before_2106.len() + self.after_2106.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn memory_usage(&self) -> usize {
        allocated(&self.before_2106) + allocated(&self.after_2106) + allocated(&self.sums)
    }

    pub(crate) fn point(&self, index: usize) -> Option<Point> {
        count_items_read(1);
        if let Some(record) = self.before_2106.get(index) {
            return Some(Point {
                created_at: record.created_at.into(),
                id: record.id,
            });
        }
        let record = self
            .after_2106
            .get(index.checked_sub(self.before_2106.len())?)?;
        Some(Point {
            created_at: record.created_at,
            id: record.id,
        })
    }

    pub(crate) fn ids(&self, range: Range<usize>) -> impl Iterator<Item = &Id> {
        let split = self.before_2106.len();
        let before = range.start.min(split)..range.end.min(split);
        let after = range.start.saturating_sub(split)..range.end.saturating_sub(split);
        let before = self.before_2106.get(before).unwrap_or_default();
        let after = self.after_2106.get(after).unwrap_or_default();
        count_items_read(before.len() + after.len());
        (before.iter().map(|record| &record.id)).chain(after.iter().map(|record| &record.id))
    }

    pub(crate) fn first_not_below(&self, bound: Point, from: usize) -> usize {
        if bound == Point::INFINITY {
            return self.len();
        }
        let is_below = |index| self.point(index).is_some_and(|point| point < bound);
        let mut low = from;
        let mut step = 1;
        while is_below(low + step - 1) {
            low += step;
            step *= 2;
        }
        let mut high = low + step - 1;
        while low < high {
            let middle = low.midpoint(high);
            if is_below(middle) {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        low
    }

    pub(crate) fn bound_before(&self, index: usize) -> Point {
        let last = index.checked_sub(1).and_then(|last| self.point(last));
        match (last, self.point(index)) {
            (None, _) => Point::START,
            (_, None) => Point::INFINITY,
            (Some(last), Some(next)) => Point::shortest_between(last, next),
        }
    }

    pub(crate) fn fingerprint(&self, range: Range<usize>) -> Fingerprint {
        let count = range.len();
        let sum = if count <= SUM_INTERVAL {
            self.sum_of(IdSum::default(), range)
        } else {
            self.sum_before(range.end)
                .minus(self.sum_before(range.start))
        };
        sum.fingerprint(count)
    }

    fn sum_before(&self, index: usize) -> IdSum {
        let interval = index / SUM_INTERVAL;
        let sum = self.sums.get(interval).copied().unwrap_or_default();
        self.sum_of(sum, interval * SUM_INTERVAL..index)
    }

    fn sum_of(&self, mut sum: IdSum, range: Range<usize>) -> IdSum {
        self.ids(range).for_each(|id| sum.add(id));
        sum
    }

    fn sums_at_intervals(&self) -> Vec<IdSum> {
        let mut sums = Vec::with_capacity(self.len() / SUM_INTERVAL + 1);
        let mut sum = IdSum::default();
        sums.push(sum);
        for (position, id) in (1..).zip(self.ids(0..self.len())) {
            sum.add(id);
            if position % SUM_INTERVAL == 0 {
                sums.push(sum);
            }
        }
        sums
    }
}
