#[cfg(test)]
use std::cell::Cell;

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Cost {
    pub items_read: usize,
    pub hashes: usize,
}

#[cfg(test)]
thread_local! {
    static COST: Cell<Cost> = const { Cell::new(Cost { items_read: 0, hashes: 0 }) };
}

#[inline(always)]
pub(crate) fn count_items_read(_items: usize) {
    #[cfg(test)]
    COST.with(|cost| {
        cost.set(Cost {
            items_read: cost.get().items_read + _items,
            ..cost.get()
        });
    });
}

#[inline(always)]
pub(crate) fn count_hash() {
    #[cfg(test)]
    COST.with(|cost| {
        cost.set(Cost {
            hashes: cost.get().hashes + 1,
            ..cost.get()
        });
    });
}

#[cfg(test)]
pub(crate) fn cost_of(work: impl FnOnce()) -> Cost {
    let before = COST.get();
    work();
    let after = COST.get();
    Cost {
        items_read: after.items_read - before.items_read,
        hashes: after.hashes - before.hashes,
    }
}
