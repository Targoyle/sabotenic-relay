use hashbrown::HashTable;

use crate::memory::allocated;

#[derive(Debug, Clone, Copy)]
struct Bucket {
    hash: u32,
    id: u32,
}

#[derive(Debug, Default)]
pub(crate) struct IdTable {
    buckets: HashTable<Bucket>,
}

#[inline]
fn spread(hash: u32) -> u64 {
    u64::from(hash) << 32 | u64::from(hash)
}

impl IdTable {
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
        let len = self.buckets.len();
        if len == 0 {
            self.buckets = HashTable::new();
        } else if self.buckets.capacity() > 64 && len < self.buckets.capacity() / 8 {
            self.buckets.shrink_to(len * 2, |b| spread(b.hash));
        }
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        allocated(self.buckets.allocation_size())
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.buckets.len()
    }
}
