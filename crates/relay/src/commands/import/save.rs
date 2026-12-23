use std::collections::VecDeque;

use sabotenic_store::{Store, StoreError, WriteOutcome};

use super::check::{Checked, ValidEvent};
use super::{ImportError, Tally};

const MAX_WAITING_EVENTS: usize = 4096;
const MAX_WAITING_BYTES: usize = 16 * 1024 * 1024;

pub struct Saver<'s> {
    store: &'s Store,
    budget: usize,
    now: u64,
    waiting: VecDeque<ValidEvent>,
    waiting_bytes: usize,
}

impl<'s> Saver<'s> {
    pub fn new(store: &'s Store, budget: usize, now: u64) -> Self {
        Self {
            store,
            budget,
            now,
            waiting: VecDeque::new(),
            waiting_bytes: 0,
        }
    }

    pub fn take(
        &mut self,
        checked: Checked,
        tally: &mut Tally,
        report: &mut impl FnMut(u64, &str),
    ) -> Result<(), ImportError> {
        match checked {
            Checked::Valid(event) => {
                self.waiting_bytes = self.waiting_bytes.saturating_add(event.json.len());
                self.waiting.push_back(event);
            }
            Checked::AlreadyStored => tally.already_stored += 1,
            Checked::RefusedByLimits => tally.refused_by_limits += 1,
            Checked::Invalid { line, reason } => {
                tally.invalid += 1;
                report(line, &reason);
            }
        }
        while self.waiting.len() >= MAX_WAITING_EVENTS || self.waiting_bytes >= MAX_WAITING_BYTES {
            self.save_one_batch(tally, report)?;
        }
        Ok(())
    }

    pub fn finish(
        mut self,
        tally: &mut Tally,
        report: &mut impl FnMut(u64, &str),
    ) -> Result<(), ImportError> {
        while !self.waiting.is_empty() {
            self.save_one_batch(tally, report)?;
        }
        self.clean_up_all()?;
        Ok(self.store.sync()?)
    }

    fn save_one_batch(
        &mut self,
        tally: &mut Tally,
        report: &mut impl FnMut(u64, &str),
    ) -> Result<(), ImportError> {
        let items = self.waiting.iter();
        let items = items.map(|valid| (&valid.event, &valid.json[..]));
        let written = match self.store.write_batch(items, self.now, self.budget) {
            Err(error @ StoreError::TooLarge) => {
                if let Some(first) = self.next_waiting() {
                    tally.invalid += 1;
                    report(first.line, &error.to_string());
                }
                return Ok(());
            }
            written => written?,
        };
        let mut without_space = Vec::new();
        for outcome in written.outcomes {
            let event = self.next_waiting();
            match outcome {
                WriteOutcome::Full => without_space.extend(event),
                outcome => tally.add(outcome),
            }
        }
        if without_space.is_empty() {
            if written.cleaned.has_backlog {
                self.store.clean_up(self.now, self.budget)?;
            }
            return Ok(());
        }
        let removed = written.cleaned.removed + self.clean_up_all()?;
        if removed == 0 {
            return Err(ImportError::Full);
        }
        for event in without_space.into_iter().rev() {
            self.waiting_bytes = self.waiting_bytes.saturating_add(event.json.len());
            self.waiting.push_front(event);
        }
        Ok(())
    }

    fn next_waiting(&mut self) -> Option<ValidEvent> {
        let event = self.waiting.pop_front()?;
        self.waiting_bytes = self.waiting_bytes.saturating_sub(event.json.len());
        Some(event)
    }

    fn clean_up_all(&self) -> Result<u64, ImportError> {
        let mut removed = 0;
        loop {
            let cleaned = self.store.clean_up(self.now, self.budget)?;
            removed += cleaned.removed;
            if !cleaned.has_backlog {
                return Ok(removed);
            }
        }
    }
}

impl Tally {
    fn add(&mut self, outcome: WriteOutcome) {
        let count = match outcome {
            WriteOutcome::Stored | WriteOutcome::Replaced => &mut self.stored,
            WriteOutcome::Duplicate => &mut self.already_stored,
            WriteOutcome::Superseded => &mut self.superseded,
            WriteOutcome::Deleted => &mut self.deleted,
            WriteOutcome::Expired => &mut self.expired,
            WriteOutcome::Ephemeral => &mut self.ephemeral,
            WriteOutcome::Full => return,
        };
        *count += 1;
    }
}
