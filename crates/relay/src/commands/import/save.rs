use sabotenic_store::{Store, StoreError, WriteOutcome};

use super::check::{Checked, ValidEvent};
use super::{ImportError, Tally};

const MAX_WAITING_EVENTS: usize = 4096;
const MAX_WAITING_BYTES: usize = 16 * 1024 * 1024;

pub struct Saver<'s> {
    store: &'s Store,
    budget: usize,
    now: u64,
    waiting: Vec<ValidEvent>,
    waiting_bytes: usize,
}

impl<'s> Saver<'s> {
    pub fn new(store: &'s Store, budget: usize, now: u64) -> Self {
        Self {
            store,
            budget,
            now,
            waiting: Vec::new(),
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
                self.waiting_bytes += event.json.len();
                self.waiting.push(event);
            }
            Checked::AlreadyStored => tally.already_stored += 1,
            Checked::RefusedByLimits => tally.refused_by_limits += 1,
            Checked::Invalid { line, reason } => {
                tally.invalid += 1;
                report(line, &reason);
            }
        }
        if self.waiting.len() >= MAX_WAITING_EVENTS || self.waiting_bytes >= MAX_WAITING_BYTES {
            self.save_waiting(tally, report)?;
        }
        Ok(())
    }

    pub fn finish(
        mut self,
        tally: &mut Tally,
        report: &mut impl FnMut(u64, &str),
    ) -> Result<(), ImportError> {
        self.save_waiting(tally, report)?;
        self.clean_up_all()?;
        Ok(self.store.sync()?)
    }

    fn save_waiting(
        &mut self,
        tally: &mut Tally,
        report: &mut impl FnMut(u64, &str),
    ) -> Result<(), ImportError> {
        self.waiting_bytes = 0;
        let waiting = std::mem::take(&mut self.waiting);
        let waiting: Vec<&ValidEvent> = waiting.iter().collect();
        let without_space = self.save(&waiting, tally, report)?;
        if without_space.is_empty() {
            return Ok(());
        }
        self.clean_up_all()?;
        match self.save(&without_space, tally, report)?.is_empty() {
            true => Ok(()),
            false => Err(ImportError::Full),
        }
    }

    fn save<'e>(
        &self,
        events: &[&'e ValidEvent],
        tally: &mut Tally,
        report: &mut impl FnMut(u64, &str),
    ) -> Result<Vec<&'e ValidEvent>, ImportError> {
        let mut without_space = Vec::new();
        let mut rest = events;
        while let Some((first, others)) = rest.split_first() {
            let items = rest.iter().map(|valid| (&valid.event, &valid.json[..]));
            let written = match self.store.write_batch(items, self.now, self.budget) {
                Err(error @ StoreError::TooLarge) => {
                    tally.invalid += 1;
                    report(first.line, &error.to_string());
                    rest = others;
                    continue;
                }
                written => written?,
            };
            for (event, outcome) in rest.iter().zip(&written.outcomes) {
                match outcome {
                    WriteOutcome::Full => without_space.push(*event),
                    outcome => tally.add(*outcome),
                }
            }
            rest = rest.get(written.outcomes.len()..).unwrap_or_default();
            if written.cleaned.has_backlog {
                self.store.clean_up(self.now, self.budget)?;
            }
        }
        Ok(without_space)
    }

    fn clean_up_all(&self) -> Result<(), ImportError> {
        while self.store.clean_up(self.now, self.budget)?.has_backlog {}
        Ok(())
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
