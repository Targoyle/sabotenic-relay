use sabotenic_proto::Filter;

use crate::query::Progress;
use crate::record::Record;
use crate::snapshot::Snapshot;
use crate::store::{BYTES_PER_UNIT, Store};
use crate::{Result, StoreError};

#[derive(Debug, Clone)]
pub struct Export {
    filter: Filter,
    next_serial: u64,
    damaged: u64,
    is_done: bool,
}

impl Export {
    pub fn new(filter: Filter) -> Self {
        Self {
            filter,
            next_serial: 0,
            damaged: 0,
            is_done: false,
        }
    }

    pub fn damaged(&self) -> u64 {
        self.damaged
    }

    pub fn is_done(&self) -> bool {
        self.is_done
    }

    fn select<'s>(
        &self,
        snapshot: &'s Snapshot<'_>,
        serial: u64,
        now: u64,
    ) -> Result<Option<Record<'s>>> {
        let Some(record) = snapshot.record(serial)? else {
            return Ok(None);
        };
        let is_wanted = !record.is_expired(now) && record.matches(&self.filter)?;
        Ok(is_wanted.then_some(record))
    }
}

impl Store {
    pub fn export_step(
        &self,
        export: &mut Export,
        now: u64,
        budget: usize,
        mut sink: impl FnMut(&Record<'_>),
    ) -> Result<Progress> {
        if export.is_done {
            return Ok(Progress::Done);
        }
        let snapshot = self.snapshot()?;
        let mut left = budget.max(1);
        for serial in snapshot.serials(export.next_serial..u64::MAX)? {
            let serial = match serial {
                Ok(serial) => serial,
                Err(StoreError::Corrupt(_)) => {
                    export.damaged += 1;
                    continue;
                }
                Err(error) => return Err(error),
            };
            if left == 0 {
                export.next_serial = serial;
                return Ok(Progress::More);
            }
            export.next_serial = serial.saturating_add(1);
            left = left.saturating_sub(1);
            match export.select(&snapshot, serial, now) {
                Ok(Some(record)) => {
                    left = left.saturating_sub(record.json().len() / BYTES_PER_UNIT);
                    sink(&record);
                }
                Ok(None) => {}
                Err(StoreError::Corrupt(_)) => export.damaged += 1,
                Err(error) => return Err(error),
            }
        }
        export.is_done = true;
        Ok(Progress::Done)
    }
}
