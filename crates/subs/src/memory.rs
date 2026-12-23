use crate::cost::count_copies;

pub(crate) const ALLOCATION_OVERHEAD: usize = 16;

pub(crate) fn allocated(bytes: usize) -> usize {
    if bytes == 0 {
        0
    } else {
        bytes + ALLOCATION_OVERHEAD
    }
}

pub(crate) const fn table_bytes_per_entry<T>() -> usize {
    (size_of::<T>() + 1) * 8 / 7
}

pub(crate) fn reserve_half_more<T>(items: &mut Vec<T>, min: usize, max_len: usize) {
    if items.len() == items.capacity() {
        let room = max_len.saturating_sub(items.len());
        count_copies(items.len());
        items.reserve_exact((items.len() / 2).max(min).min(room));
    }
}

const ITEMS_DROPPED_PER_STEP: usize = 64;
const BYTES_RELEASED_PER_STEP: usize = 4096;

pub(crate) fn steps_to_drop(items: usize, bytes: usize) -> usize {
    items / ITEMS_DROPPED_PER_STEP + bytes / BYTES_RELEASED_PER_STEP
}
