const PAGE_BYTES: usize = 1 << 16;
const MOST_PAGES: usize = 1 << 16;
const ALLOCATION_OVERHEAD: usize = 16;

#[derive(Default)]
pub(crate) struct Arena {
    pages: Vec<Box<[u8]>>,
    used_in_last: usize,
}

impl Arena {
    pub(crate) fn can_hold(&self, chunks: usize, longest: usize) -> bool {
        let pages = chunks.div_ceil(PAGE_BYTES / longest - 1) + 1;
        self.pages.len() + pages < MOST_PAGES
    }

    pub(crate) fn allocate(&mut self, len: usize) -> u32 {
        if self.pages.is_empty() || self.used_in_last + len > PAGE_BYTES {
            self.pages.push(vec![0; PAGE_BYTES].into_boxed_slice());
            self.used_in_last = 0;
        }
        let at = (self.pages.len() - 1) * PAGE_BYTES + self.used_in_last;
        self.used_in_last += len;
        at as u32
    }

    pub(crate) fn slice(&self, at: u32, len: usize) -> &[u8] {
        let start = at as usize % PAGE_BYTES;
        &self.pages[at as usize / PAGE_BYTES][start..start + len]
    }

    pub(crate) fn slice_mut(&mut self, at: u32, len: usize) -> &mut [u8] {
        let start = at as usize % PAGE_BYTES;
        &mut self.pages[at as usize / PAGE_BYTES][start..start + len]
    }

    pub(crate) fn memory_usage(&self) -> usize {
        self.pages.len() * (PAGE_BYTES + ALLOCATION_OVERHEAD)
            + self.pages.capacity() * size_of::<Box<[u8]>>()
    }
}
