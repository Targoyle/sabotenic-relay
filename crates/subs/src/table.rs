use hashbrown::HashTable;

use crate::memory::{allocated, steps_to_release};

#[derive(Debug, Clone, Copy)]
struct Bucket {
    hash: u32,
    id: u32,
}

const BYTES_PER_ENTRY: usize = (size_of::<Bucket>() + 1) * 8 / 7;

#[derive(Debug, Default)]
pub(crate) struct IdTable {
    buckets: HashTable<Bucket>,
}

#[inline]
fn spread(hash: u32) -> u64 {
    u64::from(hash) << 32 | u64::from(hash)
}

impl IdTable {
    pub(crate) fn with_capacity(capacity: usize) -> Self {
        Self {
            buckets: HashTable::with_capacity(capacity),
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.buckets.len()
    }

    #[inline]
    pub(crate) fn find(&self, hash: u32, mut same: impl FnMut(u32) -> bool) -> Option<u32> {
        self.buckets
            .find(spread(hash), |b| b.hash == hash && same(b.id))
            .map(|b| b.id)
    }

    pub(crate) fn insert(&mut self, hash: u32, id: u32) {
        self.buckets
            .insert_unique(spread(hash), Bucket { hash, id }, |b| spread(b.hash));
    }

    pub(crate) fn remove(&mut self, hash: u32, id: u32) {
        if let Ok(entry) = self.buckets.find_entry(spread(hash), |b| b.id == id) {
            entry.remove();
        }
    }

    pub(crate) fn dismantle_some(&mut self) -> Option<usize> {
        let bytes = self.buckets.allocation_size();
        if bytes == 0 {
            return None;
        }
        self.buckets = HashTable::new();
        Some(steps_to_release(bytes))
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        allocated(self.buckets.allocation_size())
    }

    pub(crate) fn free_bytes(&self) -> usize {
        (self.buckets.allocation_size()).saturating_sub(self.len() * BYTES_PER_ENTRY)
    }
}
