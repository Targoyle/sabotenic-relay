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

const ITEMS_DROPPED_AT_ONCE: usize = 1024;
const ITEMS_DROPPED_PER_STEP: usize = 64;
const BYTES_RELEASED_PER_STEP: usize = 4096;

pub(crate) fn dismantle_some<T>(items: &mut Vec<T>) -> Option<usize> {
    if !items.is_empty() {
        let dropped = items.len().min(ITEMS_DROPPED_AT_ONCE);
        items.truncate(items.len() - dropped);
        return Some(dropped / ITEMS_DROPPED_PER_STEP);
    }
    if items.capacity() == 0 {
        return None;
    }
    let bytes = items.capacity() * size_of::<T>();
    *items = Vec::new();
    Some(steps_to_release(bytes))
}

pub(crate) fn steps_to_release(bytes: usize) -> usize {
    bytes / BYTES_RELEASED_PER_STEP
}
