use crate::memory::{ALLOCATION_OVERHEAD, allocated, reserve_half_more, steps_to_drop};

const SEGMENT_BITS: u32 = 12;
const SEGMENT: usize = 1 << SEGMENT_BITS;
const MIN_GROWTH: usize = 4;

#[derive(Debug)]
pub(crate) struct Segmented<T> {
    segments: Vec<Vec<T>>,
    capacity: usize,
}

#[inline]
pub(crate) fn segment_of(at: usize) -> usize {
    at >> SEGMENT_BITS
}

impl<T> Segmented<T> {
    pub(crate) const fn new() -> Self {
        Self {
            segments: Vec::new(),
            capacity: 0,
        }
    }

    pub(crate) fn len(&self) -> usize {
        match self.segments.split_last() {
            None => 0,
            Some((last, full)) => full.len() * SEGMENT + last.len(),
        }
    }

    pub(crate) fn capacity(&self) -> usize {
        self.capacity
    }

    pub(crate) fn push(&mut self, item: T) {
        if self
            .segments
            .last()
            .is_none_or(|last| last.len() == SEGMENT)
        {
            let first_capacity = if self.segments.is_empty() {
                MIN_GROWTH
            } else {
                SEGMENT / 2
            };
            reserve_half_more(&mut self.segments, 1, usize::MAX);
            let segment = Vec::with_capacity(first_capacity);
            self.capacity += segment.capacity();
            self.segments.push(segment);
        }
        if let Some(last) = self.segments.last_mut() {
            let before = last.capacity();
            reserve_half_more(last, MIN_GROWTH, SEGMENT);
            self.capacity += last.capacity() - before;
            last.push(item);
        }
    }

    #[inline]
    pub(crate) fn get(&self, at: usize) -> Option<&T> {
        self.segments.get(segment_of(at))?.get(at % SEGMENT)
    }

    #[inline]
    pub(crate) fn get_mut(&mut self, at: usize) -> Option<&mut T> {
        self.segments.get_mut(segment_of(at))?.get_mut(at % SEGMENT)
    }

    pub(crate) fn dismantle_some(&mut self) -> Option<usize> {
        let segment = self.segments.pop()?;
        Some(self.release(segment))
    }

    pub(crate) fn release_segment(&mut self, segment: usize) -> usize {
        let released = self.segments.get_mut(segment).map(std::mem::take);
        released.map_or(0, |segment| self.release(segment))
    }

    fn release(&mut self, segment: Vec<T>) -> usize {
        self.capacity -= segment.capacity();
        steps_to_drop(segment.len(), segment.capacity() * size_of::<T>())
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        self.capacity * size_of::<T>()
            + self.segments.len() * ALLOCATION_OVERHEAD
            + allocated(self.segments.capacity() * size_of::<Vec<T>>())
    }

    #[cfg(test)]
    pub(crate) fn iter(&self) -> impl Iterator<Item = (usize, &T)> {
        (self.segments.iter().zip(0..)).flat_map(|(segment, nth)| (nth * SEGMENT..).zip(segment))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn チャンクをまたいでも挿入順に参照でき末尾チャンクから解放される() {
        let mut items = Segmented::new();
        for n in 0..SEGMENT * 3 + 1 {
            assert_eq!(items.len(), n);
            items.push(n);
            assert!(items.capacity() <= (n + 1) * 3 / 2 + MIN_GROWTH, "{n}");
        }
        assert!(items.iter().all(|(at, item)| at == *item));
        assert_eq!(items.iter().count(), SEGMENT * 3 + 1);
        for at in [0, SEGMENT - 1, SEGMENT, SEGMENT * 3] {
            assert_eq!(items.get(at), Some(&at));
            assert_eq!(items.get_mut(at), Some(&mut { at }));
        }
        assert_eq!(items.get(SEGMENT * 3 + 1), None);
        assert_eq!(items.get(usize::MAX), None);

        let capacity = items.capacity();
        assert!(items.release_segment(1) > 0);
        assert_eq!(items.capacity(), capacity - SEGMENT);
        assert_eq!(items.get(SEGMENT), None);
        assert_eq!(items.get(SEGMENT * 2), Some(&(SEGMENT * 2)));
        assert!(items.iter().all(|(at, item)| at == *item));
        for _ in 0..4 {
            assert!(items.dismantle_some().is_some());
        }
        assert_eq!((items.dismantle_some(), items.capacity()), (None, 0));
    }
}
