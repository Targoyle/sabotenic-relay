use crate::{cost::count_copies, memory::allocated};

#[derive(Debug, Default)]
pub(crate) struct Marks {
    words: Vec<u64>,
}

#[inline]
fn place(id: u32) -> (usize, u64) {
    ((id / 64) as usize, 1 << (id % 64))
}

impl Marks {
    pub(crate) fn make_room_for(&mut self, id: u32) {
        let (word, _) = place(id);
        if word >= self.words.len() {
            if word >= self.words.capacity() {
                count_copies(self.words.len());
            }
            self.words.resize(word + 1, 0);
        }
    }

    #[inline]
    pub(crate) fn set(&mut self, id: u32) -> bool {
        let (word, bit) = place(id);
        let newly = self.words[word] & bit == 0;
        self.words[word] |= bit;
        newly
    }

    #[inline]
    pub(crate) fn clear(&mut self, id: u32) {
        let (word, bit) = place(id);
        self.words[word] &= !bit;
    }

    #[inline]
    pub(crate) fn contains(&self, id: u32) -> bool {
        let (word, bit) = place(id);
        self.words[word] & bit != 0
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        allocated(self.words.capacity() * size_of::<u64>())
    }

    pub(crate) fn free_bytes(&self, ids_in_use: usize) -> usize {
        let words_in_use = ids_in_use.div_ceil(u64::BITS as usize);
        self.words.capacity().saturating_sub(words_in_use) * size_of::<u64>()
    }

    #[cfg(test)]
    pub(crate) fn is_clear(&self) -> bool {
        self.words.iter().all(|&word| word == 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 設定したマークのみが有効になっている() {
        let mut marks = Marks::default();
        marks.make_room_for(200);
        for id in [0, 63, 64, 200] {
            assert!(!marks.contains(id));
            assert!(marks.set(id));
            assert!(!marks.set(id));
            assert!(marks.contains(id));
        }
        assert!(!marks.contains(1) && !marks.contains(127) && !marks.contains(199));
        for id in [0, 63, 64, 200] {
            marks.clear(id);
        }
        assert!(marks.is_clear());
    }
}
