use std::ops::Bound;

use crate::Result;
use crate::cleanup::EraseStep;
use crate::keys::{Index, Prefix, Slot, Tail};
use crate::record::Record;
use crate::write::Writer;

const ENTRIES_PER_UNIT: usize = 8;
const TAGS_PER_UNIT: usize = 16;

#[derive(Debug, Clone, Copy)]
pub(crate) struct Scan {
    pub(crate) index: Index,
    pub(crate) prefix: Prefix,
    pub(crate) after: Tail,
    pub(crate) last: Tail,
    pub(crate) cost_per_target: usize,
    pub(crate) budget: usize,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Examined {
    pub(crate) is_target: bool,
    pub(crate) tags_read: usize,
}

#[derive(Debug)]
pub(crate) struct Found {
    pub(crate) index: Index,
    pub(crate) targets: Vec<Slot>,
    pub(crate) damaged: Vec<Vec<u8>>,
    pub(crate) stopped_after: Option<Tail>,
    pub(crate) spent: usize,
}

impl Found {
    pub(crate) fn as_step(&self) -> EraseStep {
        EraseStep {
            spent: self.spent,
            damaged: self.damaged.len() as u64,
        }
    }
}

impl Writer<'_> {
    pub(crate) fn find_targets(
        &self,
        scan: &Scan,
        may_be_target: impl Fn(Slot, &[u8]) -> bool,
        mut examine: impl FnMut(&Record<'_>) -> Examined,
    ) -> Result<Found> {
        let start = scan.prefix.key(scan.after);
        let end = scan.prefix.key(scan.last);
        let range = (
            Bound::Excluded(start.as_slice()),
            Bound::Included(end.as_slice()),
        );

        let mut stopped_after = None;
        let mut passed = scan.after;
        let (mut entries, mut reading) = (0usize, 0usize);
        let mut targets: Vec<Slot> = Vec::new();
        let mut damaged: Vec<Vec<u8>> = Vec::new();
        let cost = |entries: usize, reading: usize, targets: usize| {
            (entries / ENTRIES_PER_UNIT)
                .saturating_add(reading)
                .saturating_add(targets.saturating_mul(scan.cost_per_target))
        };
        for entry in self.dbs.index(scan.index).range(&self.txn, &range)? {
            if entries > 0 && cost(entries, reading, targets.len()) >= scan.budget {
                stopped_after = Some(passed);
                break;
            }
            let (key, value) = entry?;
            entries += 1;
            let Some(tail) = Tail::parse(key, scan.prefix.len()) else {
                damaged.push(key.to_vec());
                continue;
            };
            passed = tail;
            if !may_be_target(tail.slot, value) {
                continue;
            }
            reading += 1;
            if self.dbs.is_removed(&self.txn, tail.slot)? {
                continue;
            }
            let bytes = self.dbs.events.get(&self.txn, &tail.slot.serial_key())?;
            let is_target = match bytes.map(Record::parse) {
                Some(Ok(rec)) => {
                    let examined = examine(&rec);
                    reading = reading.saturating_add(examined.tags_read / TAGS_PER_UNIT);
                    examined.is_target
                }
                Some(Err(_)) => true,
                None => false,
            };
            if is_target {
                targets.push(tail.slot);
            }
        }

        let spent = cost(entries, reading, targets.len()).max(1);
        Ok(Found {
            index: scan.index,
            targets,
            damaged,
            stopped_after,
            spent,
        })
    }

    pub(crate) fn discard_found(&mut self, found: &Found) -> Result<()> {
        for key in &found.damaged {
            self.changed = true;
            self.dbs.index(found.index).delete(&mut self.txn, key)?;
        }
        for slot in &found.targets {
            self.discard(*slot)?;
        }
        Ok(())
    }
}
