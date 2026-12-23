use hashbrown::HashTable;

use crate::{
    cost::count_copies,
    memory::{
        ALLOCATION_OVERHEAD, allocated, reserve_half_more, steps_to_drop, table_bytes_per_entry,
    },
};

#[derive(Debug, Clone, Copy)]
struct Bucket {
    hash: u32,
    id: u32,
}

const BYTES_PER_ENTRY: usize = table_bytes_per_entry::<Bucket>();
const ENTRIES_PER_SHARD: usize = 1600;
const SPARSEST_BUCKETS_PER_ENTRY: usize = 8;
const BITS_USED_INSIDE_SHARD: u32 = 12;

#[derive(Debug, Default)]
pub(crate) struct IdTable {
    shards: Vec<HashTable<Bucket>>,
    shard_mask: usize,
    shard_bytes: usize,
    len: usize,
}

#[inline]
fn spread(hash: u32) -> u64 {
    u64::from(hash) << 32 | u64::from(hash)
}

impl IdTable {
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    #[inline]
    fn shard_of(&self, hash: u32) -> usize {
        let shard = (hash >> BITS_USED_INSIDE_SHARD) as usize & self.shard_mask;
        if shard < self.shards.len() {
            shard
        } else {
            shard & (self.shard_mask >> 1)
        }
    }

    #[inline]
    pub(crate) fn find(&self, hash: u32, mut same: impl FnMut(u32) -> bool) -> Option<u32> {
        self.shards
            .get(self.shard_of(hash))?
            .find(spread(hash), |b| b.hash == hash && same(b.id))
            .map(|b| b.id)
    }

    pub(crate) fn insert(&mut self, hash: u32, id: u32) {
        if self.len >= self.shards.len() * ENTRIES_PER_SHARD {
            self.add_shard();
        }
        self.put(Bucket { hash, id });
        self.len += 1;
    }

    fn put(&mut self, bucket: Bucket) {
        let shard = self.shard_of(bucket.hash);
        let shard = &mut self.shards[shard];
        let before = shard.allocation_size();
        if shard.len() == shard.capacity() {
            count_copies(shard.len());
        }
        shard.insert_unique(spread(bucket.hash), bucket, |b| spread(b.hash));
        self.shard_bytes += shard.allocation_size() - before;
    }

    fn add_shard(&mut self) {
        let added = self.shards.len();
        self.shard_mask = (added + 1).next_power_of_two() - 1;
        reserve_half_more(&mut self.shards, 1, usize::MAX);
        if added == 0 {
            self.shards.push(HashTable::new());
            return;
        }
        let split = added & (self.shard_mask >> 1);
        let half = self.shards[split].len() / 2;
        let both = std::mem::replace(&mut self.shards[split], HashTable::with_capacity(half));
        self.shards.push(HashTable::with_capacity(half));
        self.shard_bytes += self.shards[split].allocation_size();
        self.shard_bytes += self.shards[added].allocation_size();
        self.shard_bytes -= both.allocation_size();
        count_copies(both.len());
        for bucket in both {
            self.put(bucket);
        }
    }

    pub(crate) fn remove(&mut self, hash: u32, id: u32) {
        let shard = self.shard_of(hash);
        if let Some(shard) = self.shards.get_mut(shard)
            && let Ok(entry) = shard.find_entry(spread(hash), |b| b.id == id)
        {
            entry.remove();
            self.len -= 1;
            if shard.len() * SPARSEST_BUCKETS_PER_ENTRY < shard.num_buckets() {
                count_copies(shard.len());
                let before = shard.allocation_size();
                shard.shrink_to(shard.len() * 2, |b| spread(b.hash));
                self.shard_bytes -= before - shard.allocation_size();
            }
        }
    }

    pub(crate) fn dismantle_some(&mut self) -> Option<usize> {
        debug_assert_eq!(self.len, 0);
        let bytes = self.shards.pop()?.allocation_size();
        self.shard_bytes -= bytes;
        Some(steps_to_drop(0, bytes))
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        self.shard_bytes
            + self.shards.len() * ALLOCATION_OVERHEAD
            + allocated(self.shards.capacity() * size_of::<HashTable<Bucket>>())
    }

    pub(crate) fn free_bytes(&self) -> usize {
        self.shard_bytes.saturating_sub(self.len * BYTES_PER_ENTRY)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hash_of(id: u32) -> u32 {
        id.wrapping_mul(0x9E37_79B1).rotate_left(16)
    }

    #[test]
    fn テーブル分割の途中でもすべての番号を引ける() {
        const IDS: u32 = ENTRIES_PER_SHARD as u32 * 9;
        let mut table = IdTable::default();
        assert_eq!(table.find(0, |_| true), None);
        for id in 0..IDS {
            table.insert(hash_of(id), id);
            if id % 997 == 0 {
                for known in 0..=id {
                    assert_eq!(table.find(hash_of(known), |id| id == known), Some(known));
                }
                assert_eq!(table.find(hash_of(id + 1), |other| other == id + 1), None);
            }
        }
        assert_eq!((table.len(), table.shards.len()), (IDS as usize, 9));
        let largest = table.shards.iter().map(HashTable::len).max();
        assert!(largest <= Some(ENTRIES_PER_SHARD * 5 / 2), "{largest:?}");
        let bytes: usize = table.shards.iter().map(HashTable::allocation_size).sum();
        assert_eq!(table.shard_bytes, bytes);

        for id in (0..IDS).filter(|id| id % 3 != 0) {
            table.remove(hash_of(id), id);
            table.remove(hash_of(id), id);
        }
        for id in 0..IDS {
            let expected = (id % 3 == 0).then_some(id);
            assert_eq!(table.find(hash_of(id), |other| other == id), expected);
        }
        for id in 0..IDS {
            table.remove(hash_of(id), id);
            assert!(table.shard_bytes <= table.len() * 160 + table.shards.len() * 64);
        }
        assert_eq!((table.len(), table.shard_bytes), (0, 0));
        while table.dismantle_some().is_some() {}
        assert_eq!(table.find(0, |_| true), None);
    }
}
