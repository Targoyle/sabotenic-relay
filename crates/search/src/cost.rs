#[cfg(test)]
use std::cell::Cell;

#[cfg(test)]
thread_local! {
    static BLOCKS: Cell<usize> = const { Cell::new(0) };
}

#[inline(always)]
pub(crate) fn count_block_read() {
    #[cfg(test)]
    BLOCKS.set(BLOCKS.get() + 1);
}

#[cfg(test)]
pub(crate) fn blocks_read_during(work: impl FnOnce()) -> usize {
    let before = BLOCKS.get();
    work();
    BLOCKS.get() - before
}
