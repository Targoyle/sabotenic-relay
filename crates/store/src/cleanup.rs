use sabotenic_proto::{EventView, Pubkey};

use crate::keys::{
    Index, IndexEntry, Prefix, Slot, Tail, index_entries, parse_expiration_key, tag_key,
};
use crate::query::Progress;
use crate::record::Record;
use crate::store::Store;
use crate::vanish::Erasure;
use crate::write::{Writer, read_record};
use crate::{Result, StoreError};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Cleaned {
    pub removed: u64,
    pub damaged: u64,
    pub has_backlog: bool,
}

impl Store {
    pub fn clean_up(&self, now: u64, budget: usize) -> Result<Cleaned> {
        let mut budget = budget.max(1);
        loop {
            match self.try_clean_up(now, budget) {
                Err(StoreError::MapFull) if budget > 1 => budget /= 2,
                result => return result,
            }
        }
    }

    pub fn discard_tagged(
        &self,
        tag: (u8, &[u8]),
        most: usize,
        is_kept: impl Fn(&Record<'_>) -> bool,
    ) -> Result<Progress> {
        let mut most = most.max(1);
        loop {
            match self.try_discard_tagged(tag, most, &is_kept) {
                Err(StoreError::MapFull) if most > 1 => most /= 2,
                result => return result,
            }
        }
    }

    fn try_discard_tagged(
        &self,
        tag: (u8, &[u8]),
        most: usize,
        is_kept: impl Fn(&Record<'_>) -> bool,
    ) -> Result<Progress> {
        let mut writer = Writer::begin(self)?;
        let slots = writer.find_tagged(tag, most, is_kept)?;
        for slot in &slots {
            writer.discard(*slot)?;
        }
        writer.commit()?;
        Ok(match slots.len() < most {
            true => Progress::Done,
            false => Progress::More,
        })
    }

    pub fn forget_journal(&self, topic: (u8, &[u8]), most: usize) -> Result<Progress> {
        let most = most.max(1);
        let mut writer = Writer::begin(self)?;
        let journal = writer.dbs.journal;
        let topic = tag_key(topic.0, topic.1);
        let keys: Vec<Vec<u8>> = journal
            .prefix_iter(&writer.txn, &topic)?
            .take(most)
            .map(|entry| Ok(entry?.0.to_vec()))
            .collect::<Result<_>>()?;
        for key in &keys {
            journal.delete(&mut writer.txn, key)?;
        }
        writer.changed |= !keys.is_empty();
        writer.commit()?;
        Ok(match keys.len() < most {
            true => Progress::Done,
            false => Progress::More,
        })
    }

    fn try_clean_up(&self, now: u64, budget: usize) -> Result<Cleaned> {
        let mut writer = Writer::begin(self)?;
        let cleaned = writer.clean(now, budget)?;
        writer.commit()?;
        Ok(cleaned)
    }
}

enum Task {
    Remove { slot: Slot, entries_done: usize },
    Erase { pubkey: Pubkey, erasure: Erasure },
    Discard { expiration_key: Vec<u8>, slot: Slot },
    DropBrokenRemoval(Vec<u8>),
    DropBrokenErasure(Vec<u8>),
    DropBrokenExpiration(Vec<u8>),
}

impl Writer<'_> {
    pub(crate) fn discard(&mut self, slot: Slot) -> Result<()> {
        self.save_progress(slot, 0)?;
        let bytes = self.dbs.events.get(&self.txn, &slot.serial_key())?;
        let Some(Ok(rec)) = bytes.map(Record::parse) else {
            return Ok(());
        };
        let by_id = IndexEntry::by_id(rec.id(), slot);
        self.remove_entry(&by_id)
    }

    fn find_tagged(
        &self,
        (name, value): (u8, &[u8]),
        most: usize,
        is_kept: impl Fn(&Record<'_>) -> bool,
    ) -> Result<Vec<Slot>> {
        let prefix = Prefix::tag(&tag_key(name, value));
        let entries = self.dbs.index(Index::Tag);
        let mut found = Vec::new();
        for entry in entries.prefix_iter(&self.txn, prefix.as_slice())? {
            let (key, _) = entry?;
            let slot = Tail::parse(key, prefix.len())
                .ok_or(StoreError::Corrupt("malformed index entry"))?
                .slot;
            if self.dbs.is_removed(&self.txn, slot)? {
                continue;
            }
            let record = read_record(&self.dbs, &self.txn, slot)?;
            let has_tag = record.indexed_tags().any(|tag| tag == (name, value));
            if has_tag && !is_kept(&record) {
                found.push(slot);
                if found.len() >= most {
                    break;
                }
            }
        }
        Ok(found)
    }

    pub(crate) fn clean(&mut self, now: u64, budget: usize) -> Result<Cleaned> {
        let mut cleaned = Cleaned::default();
        let mut left = budget;
        loop {
            let Some(task) = self.next_task(now)? else {
                return Ok(cleaned);
            };
            if left == 0 {
                cleaned.has_backlog = true;
                return Ok(cleaned);
            }
            let spent = self.perform(task, left, &mut cleaned)?;
            left = left.saturating_sub(spent);
        }
    }

    fn next_task(&self, now: u64) -> Result<Option<Task>> {
        if let Some((key, value)) = self.dbs.removing.first(&self.txn)? {
            return Ok(Some(match Slot::from_bytes(key) {
                Some(slot) => Task::Remove {
                    slot,
                    entries_done: parse_progress(value).unwrap_or(0),
                },
                None => Task::DropBrokenRemoval(key.to_vec()),
            }));
        }
        if let Some((key, value)) = self.dbs.vanishing.first(&self.txn)? {
            let found = Erasure::read(&self.dbs, &self.txn, key, value)?;
            return Ok(Some(match found {
                Some((pubkey, erasure)) => Task::Erase { pubkey, erasure },
                None => Task::DropBrokenErasure(key.to_vec()),
            }));
        }
        let Some((key, _)) = self.dbs.index(Index::Expiration).first(&self.txn)? else {
            return Ok(None);
        };
        Ok(match parse_expiration_key(key) {
            Some((expiration, _)) if expiration > now => None,
            Some((_, slot)) => Some(Task::Discard {
                expiration_key: key.to_vec(),
                slot,
            }),
            None => Some(Task::DropBrokenExpiration(key.to_vec())),
        })
    }

    fn perform(&mut self, task: Task, budget: usize, cleaned: &mut Cleaned) -> Result<usize> {
        self.changed = true;
        let by_expiration = self.dbs.index(Index::Expiration);
        match task {
            Task::Remove { slot, entries_done } => {
                return self.remove(slot, entries_done, budget, cleaned);
            }
            Task::Erase { pubkey, erasure } => {
                let step = self.erase_step(&pubkey, erasure, budget)?;
                cleaned.damaged += step.damaged;
                return Ok(step.spent);
            }
            Task::Discard {
                expiration_key,
                slot,
            } => {
                by_expiration.delete(&mut self.txn, &expiration_key)?;
                self.discard(slot)?;
                return Ok(2);
            }
            Task::DropBrokenRemoval(key) => {
                self.dbs.removing.delete(&mut self.txn, &key)?;
                cleaned.damaged += 1;
            }
            Task::DropBrokenErasure(key) => {
                self.dbs.vanishing.delete(&mut self.txn, &key)?;
                self.erasing_changed = true;
                cleaned.damaged += 1;
            }
            Task::DropBrokenExpiration(key) => {
                by_expiration.delete(&mut self.txn, &key)?;
                cleaned.damaged += 1;
            }
        }
        Ok(1)
    }

    fn remove(
        &mut self,
        slot: Slot,
        entries_done: usize,
        budget: usize,
        cleaned: &mut Cleaned,
    ) -> Result<usize> {
        let bytes = self.dbs.events.get(&self.txn, &slot.serial_key())?;
        let entries: Vec<IndexEntry> = match bytes.map(Record::parse) {
            Some(Ok(rec)) => {
                if entries_done == 0 && rec.check_tags().is_err() {
                    cleaned.damaged += 1;
                }
                index_entries(&rec, rec.address(), rec.expiration(), slot)
                    .skip(entries_done)
                    .take(budget)
                    .collect()
            }
            Some(Err(_)) | None => {
                cleaned.damaged += 1;
                Vec::new()
            }
        };
        for entry in &entries {
            self.remove_entry(entry)?;
        }

        if entries.len() == budget {
            self.save_progress(slot, entries_done.saturating_add(budget))?;
            return Ok(budget);
        }
        self.dbs.events.delete(&mut self.txn, &slot.serial_key())?;
        self.dbs.removing.delete(&mut self.txn, &slot.to_bytes())?;
        cleaned.removed += 1;
        Ok(entries.len() + 1)
    }

    fn remove_entry(&mut self, entry: &IndexEntry) -> Result<()> {
        let (db, key) = (self.dbs.index(entry.index), entry.key.as_slice());
        if entry.may_belong_to_another_event() && db.get(&self.txn, key)? != Some(entry.value()) {
            return Ok(());
        }
        db.delete(&mut self.txn, key)?;
        Ok(())
    }

    fn save_progress(&mut self, slot: Slot, entries_done: usize) -> Result<()> {
        self.changed = true;
        let progress = (entries_done as u64).to_be_bytes();
        self.dbs
            .removing
            .put(&mut self.txn, &slot.to_bytes(), &progress)?;
        Ok(())
    }
}

pub(crate) fn parse_progress(bytes: &[u8]) -> Option<usize> {
    let progress = u64::from_be_bytes(bytes.try_into().ok()?);
    usize::try_from(progress).ok()
}
