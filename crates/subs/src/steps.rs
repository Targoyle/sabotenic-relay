use crate::cost::count_update_steps;

#[derive(Debug)]
pub(crate) struct Steps {
    left: usize,
}

impl Steps {
    pub(crate) fn new(left: usize) -> Self {
        Self { left }
    }

    pub(crate) fn unlimited() -> Self {
        Self::new(usize::MAX)
    }

    pub(crate) fn are_left(&self) -> bool {
        self.left > 0
    }

    pub(crate) fn take(&mut self, wanted: usize) -> usize {
        let taken = wanted.min(self.left);
        count_update_steps(taken);
        self.left -= taken;
        taken
    }

    pub(crate) fn spend(&mut self, steps: usize) {
        count_update_steps(steps);
        self.left = self.left.saturating_sub(steps);
    }
}
