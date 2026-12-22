use crate::memory::{allocated, dismantle_some, reserve_half_more};

const MIN_GROWTH: usize = 4;

pub(crate) const NIL: u32 = u32::MAX;

#[derive(Debug)]
enum Slot<T> {
    Used(T),
    Free(u32),
}

#[derive(Debug)]
pub(crate) struct Slab<T> {
    slots: Vec<Slot<T>>,
    first_free: u32,
    len: usize,
}

impl<T> Slab<T> {
    pub(crate) const fn new() -> Self {
        Self {
            slots: Vec::new(),
            first_free: NIL,
            len: 0,
        }
    }

    pub(crate) fn with_capacity(capacity: usize) -> Self {
        Self {
            slots: Vec::with_capacity(capacity),
            ..Self::new()
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    pub(crate) fn next_id(&self) -> u32 {
        if self.first_free != NIL {
            return self.first_free;
        }
        u32::try_from(self.slots.len())
            .ok()
            .filter(|&id| id != NIL)
            .expect("要素が多すぎて番号を振れない")
    }

    pub(crate) fn insert(&mut self, value: T) -> u32 {
        let id = self.next_id();
        match self.slots.get_mut(id as usize) {
            None => {
                reserve_half_more(&mut self.slots, MIN_GROWTH);
                self.slots.push(Slot::Used(value));
            }
            Some(slot) => {
                let Slot::Free(next) = *slot else {
                    unreachable!("空き場所の列が、使用中の場所を指している");
                };
                self.first_free = next;
                *slot = Slot::Used(value);
            }
        }
        self.len += 1;
        id
    }

    pub(crate) fn remove(&mut self, id: u32) -> T {
        let slot = std::mem::replace(&mut self.slots[id as usize], Slot::Free(self.first_free));
        let Slot::Used(value) = slot else {
            unreachable!("使用中でない場所を取り除こうとした");
        };
        self.first_free = id;
        self.len -= 1;
        value
    }

    pub(crate) fn first_used_from(&self, start: u32) -> Option<u32> {
        if self.len == 0 {
            return None;
        }
        let rest = self.slots.get(start as usize..)?;
        let skipped = rest.iter().position(|slot| matches!(slot, Slot::Used(_)))?;
        Some(start + skipped as u32)
    }

    pub(crate) fn dismantle_some(&mut self) -> Option<usize> {
        debug_assert_eq!(self.len, 0);
        self.first_free = NIL;
        dismantle_some(&mut self.slots)
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        allocated(self.slots.capacity() * size_of::<Slot<T>>())
    }

    pub(crate) fn free_bytes(&self) -> usize {
        (self.slots.capacity() - self.len) * size_of::<Slot<T>>()
    }

    #[cfg(test)]
    pub(crate) fn iter(&self) -> impl Iterator<Item = (u32, &T)> {
        self.slots.iter().zip(0..).filter_map(|(slot, id)| {
            let Slot::Used(value) = slot else { return None };
            Some((id, value))
        })
    }
}

impl<T> std::ops::Index<u32> for Slab<T> {
    type Output = T;

    #[inline]
    fn index(&self, id: u32) -> &T {
        let Slot::Used(value) = &self.slots[id as usize] else {
            unreachable!("使用中でない番号で引いた");
        };
        value
    }
}

impl<T> std::ops::IndexMut<u32> for Slab<T> {
    #[inline]
    fn index_mut(&mut self, id: u32) -> &mut T {
        let Slot::Used(value) = &mut self.slots[id as usize] else {
            unreachable!("使用中でない番号で引いた");
        };
        value
    }
}
