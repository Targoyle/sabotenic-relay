use std::convert::Infallible;

use heed::RoTxn;
use sabotenic_proto::{Event, EventView, Id, Pubkey};

use crate::Result;
use crate::keys::{Index, short};
use crate::record::Record;
use crate::store::{Dbs, parse_slot};
use crate::vanish::is_being_erased;
use crate::write::{WriteItem, read_record, units_of, writing_cost};

const MOST_IDS_WITH_SAME_PREFIX: usize = 64;

pub trait Judge {
    type Refusal;

    fn start_over(&mut self);

    fn judge(
        &mut self,
        item: WriteItem<'_>,
        stored: &Stored<'_, '_>,
    ) -> std::result::Result<Consequences, Self::Refusal>;

    fn note_stored(&mut self, consequences: Consequences);

    fn before_commit(&mut self);
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Consequences {
    pub entries: Vec<LedgerEntry>,
    pub additions: Vec<Addition>,
    pub removals: Vec<Removal>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LedgerEntry {
    pub topic: (u8, Vec<u8>),
    pub name: Vec<u8>,
    pub value: Option<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Addition {
    pub event: Event,
    pub json: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Removal {
    Event(Id),
    Address {
        kind: u16,
        pubkey: Pubkey,
        identifier: String,
    },
}

impl Consequences {
    pub(crate) fn cost(&self) -> usize {
        let of_entries = self.entries.iter().map(units_of);
        let additions = self.additions.iter();
        additions
            .map(|addition| writing_cost(&addition.event, &addition.json))
            .chain(of_entries)
            .fold(0, usize::saturating_add)
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct AcceptsAll;

impl Judge for AcceptsAll {
    type Refusal = Infallible;

    fn start_over(&mut self) {}

    fn judge(
        &mut self,
        _: WriteItem<'_>,
        _: &Stored<'_, '_>,
    ) -> std::result::Result<Consequences, Infallible> {
        Ok(Consequences::default())
    }

    fn note_stored(&mut self, _: Consequences) {}

    fn before_commit(&mut self) {}
}

#[derive(Clone, Copy)]
pub struct Stored<'a, 't> {
    pub(crate) dbs: &'a Dbs,
    pub(crate) txn: &'a RoTxn<'t>,
}

impl std::fmt::Debug for Stored<'_, '_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Stored").finish_non_exhaustive()
    }
}

impl<'a> Stored<'a, '_> {
    pub fn event(&self, id: &Id) -> Result<Option<Record<'a>>> {
        let found = self
            .dbs
            .index(Index::Id)
            .get(self.txn, &short(id))?
            .map(|slot| self.record_at(slot))
            .transpose()?;
        Ok(found.flatten().filter(|record| record.id() == id))
    }

    pub fn events_with_id_prefix(
        &self,
        prefix: &[u8],
    ) -> Result<impl Iterator<Item = Result<Record<'a>>>> {
        let entries = self.dbs.index(Index::Id).prefix_iter(self.txn, prefix)?;
        let this = *self;
        Ok(entries
            .take(MOST_IDS_WITH_SAME_PREFIX)
            .filter_map(move |entry| {
                let found = entry
                    .map_err(Into::into)
                    .and_then(|(_, slot)| this.record_at(slot));
                found.transpose()
            }))
    }

    fn record_at(&self, slot: &[u8]) -> Result<Option<Record<'a>>> {
        let slot = parse_slot(slot)?;
        if self.dbs.is_removed(self.txn, slot)? {
            return Ok(None);
        }
        let record = read_record(self.dbs, self.txn, slot)?;
        let is_being_erased = is_being_erased(self.dbs, self.txn, &record, slot)?;
        Ok((!is_being_erased).then_some(record))
    }
}
