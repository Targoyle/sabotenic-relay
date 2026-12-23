use std::collections::BTreeSet;

use super::authorization::{Authorization, TIME_TOLERANCE_SECS};
use crate::moderation::Key;

const MAX_REMEMBERED: usize = 1024;

#[derive(Debug)]
pub struct UsedAuthorizations {
    refused_until: u64,
    remembered: BTreeSet<(u64, Key)>,
}

impl UsedAuthorizations {
    pub fn refusing_until(created_at: u64) -> Self {
        Self {
            refused_until: created_at,
            remembered: BTreeSet::new(),
        }
    }

    pub fn use_once(&mut self, authorization: &Authorization, now: u64) -> bool {
        self.forget_expired(now);
        let Authorization { created_at, id, .. } = *authorization;
        if created_at <= self.refused_until || !self.remembered.insert((created_at, id)) {
            return false;
        }
        if self.remembered.len() > MAX_REMEMBERED {
            self.forget_oldest();
        }
        true
    }

    fn forget_expired(&mut self, now: u64) {
        let is_expired = |created_at: u64| created_at.saturating_add(TIME_TOLERANCE_SECS) < now;
        while self
            .remembered
            .first()
            .is_some_and(|(created_at, _)| is_expired(*created_at))
        {
            self.forget_oldest();
        }
    }

    fn forget_oldest(&mut self) {
        if let Some((created_at, _)) = self.remembered.pop_first() {
            self.refused_until = self.refused_until.max(created_at);
        }
    }
}
