pub(crate) const ALLOCATION_OVERHEAD: usize = 16;

pub(crate) fn allocated(bytes: usize) -> usize {
    if bytes == 0 {
        0
    } else {
        bytes + ALLOCATION_OVERHEAD
    }
}

pub(crate) fn reserve_half_more<T>(items: &mut Vec<T>, min: usize) {
    if items.len() == items.capacity() {
        items.reserve_exact((items.len() / 2).max(min));
    }
}
