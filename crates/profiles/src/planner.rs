use std::collections::{HashSet, VecDeque};
use std::time::Duration;

use sabotenic_proto::Pubkey;

use crate::allowance::Allowance;
use crate::config::Limits;
use crate::remembered::Remembered;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Found,
    Missing,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admission {
    Queued,
    AlreadyQueued,
    AskedRecently,
    NoRoom,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    WaitForNotice,
    WaitUntil(Duration),
    Ask(Vec<Pubkey>),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Discarded {
    pub no_room: u64,
    pub too_old: u64,
}

#[derive(Debug)]
struct Waiting {
    since: Duration,
    pubkey: Pubkey,
}

#[derive(Debug)]
pub struct Planner {
    batch_wait: Duration,
    min_interval: Duration,
    max_waiting_time: Duration,
    refresh: Duration,
    retry_missing: Duration,
    retry_failed: Duration,
    max_authors: usize,
    max_waiting: usize,
    waiting: VecDeque<Waiting>,
    asked: Vec<Pubkey>,
    unanswered: HashSet<Pubkey>,
    remembered: Remembered,
    allowance: Allowance,
    next_request_at: Duration,
    discarded: Discarded,
}

impl Planner {
    pub fn new(limits: &Limits) -> Self {
        Self {
            batch_wait: Duration::from_millis(limits.batch_wait_ms),
            min_interval: Duration::from_millis(limits.min_interval_ms),
            max_waiting_time: Duration::from_secs(limits.max_waiting_secs),
            refresh: Duration::from_secs(limits.refresh_secs),
            retry_missing: Duration::from_secs(limits.retry_missing_secs),
            retry_failed: Duration::from_secs(limits.retry_failed_secs),
            max_authors: limits.max_authors_per_request.max(1),
            max_waiting: limits.max_waiting,
            waiting: VecDeque::new(),
            asked: Vec::new(),
            unanswered: HashSet::new(),
            remembered: Remembered::new(limits.max_remembered),
            allowance: Allowance::new(limits.authors_per_day, limits.authors_burst),
            next_request_at: Duration::ZERO,
            discarded: Discarded::default(),
        }
    }

    pub fn want(&mut self, now: Duration, pubkey: Pubkey) -> Admission {
        self.discard_too_old(now);
        if self.unanswered.contains(&pubkey) {
            return Admission::AlreadyQueued;
        }
        if self.remembered.is_settled(now, &pubkey) {
            return Admission::AskedRecently;
        }
        if self.waiting.len() >= self.max_waiting {
            self.discarded.no_room = self.discarded.no_room.saturating_add(1);
            return Admission::NoRoom;
        }
        self.waiting.push_back(Waiting { since: now, pubkey });
        self.unanswered.insert(pubkey);
        Admission::Queued
    }

    pub fn next_step(&mut self, now: Duration) -> Step {
        self.discard_too_old(now);
        let Some(oldest) = self.waiting.front() else {
            return Step::WaitForNotice;
        };
        if !self.asked.is_empty() {
            return Step::WaitForNotice;
        }
        let gathered_at = if self.waiting.len() >= self.max_authors {
            oldest.since
        } else {
            oldest.since.saturating_add(self.batch_wait)
        };
        let ready_at = gathered_at
            .max(self.next_request_at)
            .max(self.allowance.available_at());
        if now < ready_at {
            return Step::WaitUntil(ready_at);
        }
        let count = self
            .waiting
            .len()
            .min(self.max_authors)
            .min(self.allowance.available(now).max(1));
        self.allowance.take(now, count);
        self.next_request_at = now.saturating_add(self.min_interval);
        self.asked = self.waiting.drain(..count).map(|w| w.pubkey).collect();
        Step::Ask(self.asked.clone())
    }

    pub fn finish(&mut self, now: Duration, outcome_of: impl Fn(&Pubkey) -> Outcome) {
        for pubkey in std::mem::take(&mut self.asked) {
            self.unanswered.remove(&pubkey);
            let settled_for = match outcome_of(&pubkey) {
                Outcome::Found => self.refresh,
                Outcome::Missing => self.retry_missing,
                Outcome::Failed => self.retry_failed,
            };
            let ask_again_at = now.saturating_add(settled_for);
            self.remembered.remember(now, pubkey, ask_again_at);
        }
    }

    pub fn take_discarded(&mut self) -> Discarded {
        std::mem::take(&mut self.discarded)
    }

    fn discard_too_old(&mut self, now: Duration) {
        while let Some(oldest) = self.waiting.front()
            && now.saturating_sub(oldest.since) > self.max_waiting_time
        {
            self.unanswered.remove(&oldest.pubkey);
            self.waiting.pop_front();
            self.discarded.too_old = self.discarded.too_old.saturating_add(1);
        }
    }
}

#[cfg(test)]
mod tests;
