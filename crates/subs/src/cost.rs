#[cfg(test)]
use std::cell::Cell;

#[cfg(test)]
thread_local! {
    static STEPS: Cell<usize> = const { Cell::new(0) };
    static COPIES: Cell<usize> = const { Cell::new(0) };
    static UPDATE_STEPS: Cell<usize> = const { Cell::new(0) };
}

#[inline(always)]
pub(crate) fn count_step() {
    #[cfg(test)]
    STEPS.set(STEPS.get() + 1);
}

#[inline(always)]
pub(crate) fn count_copies(_items: usize) {
    #[cfg(test)]
    COPIES.set(COPIES.get() + _items);
}

#[inline(always)]
pub(crate) fn count_update_steps(_steps: usize) {
    #[cfg(test)]
    UPDATE_STEPS.set(UPDATE_STEPS.get() + _steps);
}

#[cfg(test)]
pub(crate) fn steps_during(work: impl FnOnce()) -> usize {
    let before = STEPS.get();
    work();
    STEPS.get() - before
}

#[cfg(test)]
pub(crate) fn copies_during(work: impl FnOnce()) -> usize {
    let before = COPIES.get();
    work();
    COPIES.get() - before
}

#[cfg(test)]
pub(crate) fn update_steps_during(work: impl FnOnce()) -> usize {
    let before = UPDATE_STEPS.get();
    work();
    UPDATE_STEPS.get() - before
}
