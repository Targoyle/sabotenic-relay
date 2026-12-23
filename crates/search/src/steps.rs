#[derive(Debug)]
pub(crate) struct Steps {
    left: usize,
}

impl Steps {
    pub(crate) fn new(left: usize) -> Self {
        Self { left }
    }

    pub(crate) fn are_left(&self) -> bool {
        self.left > 0
    }

    pub(crate) fn spend(&mut self, steps: usize) {
        self.left = self.left.saturating_sub(steps);
    }
}
