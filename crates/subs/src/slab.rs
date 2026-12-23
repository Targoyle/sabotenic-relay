use crate::{
    memory::allocated,
    segmented::{Segmented, segment_of},
};

pub(crate) const NIL: u32 = u32::MAX;

#[derive(Debug)]
enum Slot<T> {
    Used(T),
    Free(u32),
}

#[derive(Debug)]
pub(crate) struct Slab<T> {
    slots: Segmented<Slot<T>>,
    first_free: u32,
    len: usize,
    used_in_segment: Vec<u32>,
    segments_to_release: usize,
}

impl<T> Slab<T> {
    pub(crate) const fn new() -> Self {
        Self {
            slots: Segmented::new(),
            first_free: NIL,
            len: 0,
            used_in_segment: Vec::new(),
            segments_to_release: 0,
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
            .expect("too many elements to assign an id")
    }

    pub(crate) fn insert(&mut self, value: T) -> u32 {
        let id = self.next_id();
        if self.first_free == NIL {
            self.slots.push(Slot::Used(value));
        } else if let Some(slot) = self.slots.get_mut(id as usize) {
            let Slot::Free(next) = *slot else {
                unreachable!("free list points to a used slot");
            };
            self.first_free = next;
            *slot = Slot::Used(value);
        }
        self.len += 1;
        match self.used_in_segment.get_mut(segment_of(id as usize)) {
            Some(used) => *used += 1,
            None => self.used_in_segment.push(1),
        }
        id
    }

    pub(crate) fn remove(&mut self, id: u32) -> T {
        let freed = Slot::Free(self.first_free);
        let slot = self.slots.get_mut(id as usize);
        let Some(Slot::Used(value)) = slot.map(|slot| std::mem::replace(slot, freed)) else {
            unreachable!("tried to remove an unused slot");
        };
        self.first_free = id;
        self.len -= 1;
        let segment = segment_of(id as usize);
        if let Some(used) = self.used_in_segment.get_mut(segment) {
            *used -= 1;
            if *used == 0 && segment < self.segments_to_release {
                self.slots.release_segment(segment);
            }
        }
        value
    }

    pub(crate) fn has_slot(&self, id: u32) -> bool {
        (id as usize) < self.slots.len()
    }

    #[inline]
    pub(crate) fn get(&self, id: u32) -> Option<&T> {
        match self.slots.get(id as usize) {
            Some(Slot::Used(value)) => Some(value),
            _ => None,
        }
    }

    pub(crate) fn release_next_empty_segment(&mut self) -> Option<usize> {
        loop {
            let segment = self.segments_to_release;
            let used = self.used_in_segment.get(segment)?;
            self.segments_to_release += 1;
            if *used == 0 {
                return Some(self.slots.release_segment(segment));
            }
        }
    }

    pub(crate) fn dismantle_some(&mut self) -> Option<usize> {
        debug_assert_eq!(self.len, 0);
        self.first_free = NIL;
        self.slots.dismantle_some()
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        self.slots.heap_bytes() + allocated(self.used_in_segment.capacity() * size_of::<u32>())
    }

    pub(crate) fn free_bytes(&self) -> usize {
        (self.slots.capacity() - self.len) * size_of::<Slot<T>>()
    }

    #[cfg(test)]
    pub(crate) fn iter(&self) -> impl Iterator<Item = (u32, &T)> {
        self.slots.iter().filter_map(|(at, slot)| {
            let Slot::Used(value) = slot else { return None };
            Some((at as u32, value))
        })
    }
}

impl<T> std::ops::Index<u32> for Slab<T> {
    type Output = T;

    #[inline]
    fn index(&self, id: u32) -> &T {
        let Some(Slot::Used(value)) = self.slots.get(id as usize) else {
            unreachable!("looked up an unused id");
        };
        value
    }
}

impl<T> std::ops::IndexMut<u32> for Slab<T> {
    #[inline]
    fn index_mut(&mut self, id: u32) -> &mut T {
        let Some(Slot::Used(value)) = self.slots.get_mut(id as usize) else {
            unreachable!("looked up an unused id");
        };
        value
    }
}
