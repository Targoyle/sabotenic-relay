use heed::RoTxn;
use sabotenic_proto::{EventView, Id, Pubkey};

use crate::Result;
use crate::cleanup::EraseStep;
use crate::keys::{Index, Prefix, Slot, TAIL_LEN, Tail, short};
use crate::record::Record;
use crate::scan::{Examined, Found, Scan};
use crate::store::{Dbs, Store};
use crate::write::Writer;

const COST_PER_TARGET: usize = 2;
const SEARCH_BUDGET: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BanErasure {
    before_serial: u64,
    passed: Tail,
    kept: Vec<u64>,
}

impl Store {
    pub fn erase_event(&self, id: &Id) -> Result<bool> {
        let mut writer = Writer::begin(self)?;
        let found = writer.find_erasable(id)?;
        if let Some((slot, _)) = found {
            writer.discard(slot)?;
        }
        writer.commit()?;
        Ok(found.is_some())
    }

    pub fn erase_author(&self, pubkey: &Pubkey, kept: &[Id]) -> Result<bool> {
        let mut writer = Writer::begin(self)?;
        let mut serials = Vec::new();
        for id in kept {
            if let Some((slot, author)) = writer.find_erasable(id)?
                && author == *pubkey
            {
                serials.push(slot.serial());
            }
        }
        let erasure = BanErasure::new(writer.next_serial, serials);
        let found = writer.find_banned(pubkey, &erasure, SEARCH_BUDGET)?;
        let may_have_targets = !found.targets.is_empty() || found.stopped_after.is_some();
        if may_have_targets {
            writer.save_ban_erasure(pubkey, &erasure)?;
            writer.erasing_changed = true;
        }
        writer.commit()?;
        Ok(may_have_targets)
    }
}

impl Writer<'_> {
    fn find_erasable(&self, id: &Id) -> Result<Option<(Slot, Pubkey)>> {
        let Some(slot) = self.find(Index::Id, &short(id))? else {
            return Ok(None);
        };
        let bytes = self.dbs.events.get(&self.txn, &slot.serial_key())?;
        let Some(Ok(rec)) = bytes.map(Record::parse) else {
            return Ok(None);
        };
        let is_erasable = rec.id() == id
            && !self.is_erased_by_ban(rec.pubkey(), slot)?
            && !self.is_wrap_being_erased(&rec, slot)?;
        Ok(is_erasable.then_some((slot, *rec.pubkey())))
    }

    pub(crate) fn is_erased_by_ban(&self, author: &Pubkey, slot: Slot) -> Result<bool> {
        is_erased_by_ban(&self.dbs, &self.txn, author, slot)
    }

    fn save_ban_erasure(&mut self, pubkey: &Pubkey, erasure: &BanErasure) -> Result<()> {
        self.changed = true;
        let value = erasure.to_bytes();
        self.dbs.erasing_banned.put(&mut self.txn, pubkey, &value)
    }

    pub(crate) fn erase_banned_step(
        &mut self,
        pubkey: &Pubkey,
        erasure: BanErasure,
        budget: usize,
    ) -> Result<EraseStep> {
        let found = self.find_banned(pubkey, &erasure, budget)?;
        self.discard_found(&found)?;
        match found.stopped_after {
            Some(passed) => self.save_ban_erasure(pubkey, &BanErasure { passed, ..erasure })?,
            None => {
                self.dbs.erasing_banned.delete(&mut self.txn, pubkey)?;
                self.erasing_changed = true;
            }
        }
        Ok(found.as_step())
    }

    fn find_banned(&self, pubkey: &Pubkey, erasure: &BanErasure, budget: usize) -> Result<Found> {
        let scan = Scan {
            index: Index::Author,
            prefix: Prefix::author(pubkey),
            after: erasure.passed,
            last: Tail::oldest(None),
            cost_per_target: COST_PER_TARGET,
            budget,
        };
        self.find_targets(
            &scan,
            |slot, _| erasure.covers(slot),
            |rec| Examined {
                is_target: rec.pubkey() == pubkey,
                tags_read: 0,
            },
        )
    }
}

pub(crate) fn is_erased_by_ban(
    dbs: &Dbs,
    txn: &RoTxn<'_>,
    author: &Pubkey,
    slot: Slot,
) -> Result<bool> {
    let value = dbs.erasing_banned.get(txn, author)?;
    let erasure = value.and_then(BanErasure::parse);
    Ok(erasure.is_some_and(|erasure| erasure.covers(slot)))
}

impl BanErasure {
    fn new(before_serial: u64, mut kept: Vec<u64>) -> Self {
        kept.sort_unstable();
        kept.dedup();
        Self {
            before_serial,
            passed: Tail::newest(None),
            kept,
        }
    }

    pub(crate) fn covers(&self, slot: Slot) -> bool {
        let serial = slot.serial();
        serial < self.before_serial && self.kept.binary_search(&serial).is_err()
    }

    fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + TAIL_LEN + 8 * self.kept.len());
        out.extend(self.before_serial.to_be_bytes());
        out.extend(self.passed.to_bytes());
        out.extend(self.kept.iter().flat_map(|serial| serial.to_be_bytes()));
        out
    }

    pub(crate) fn parse(bytes: &[u8]) -> Option<Self> {
        let (before_serial, rest) = bytes.split_first_chunk::<8>()?;
        let (passed, rest) = rest.split_first_chunk::<TAIL_LEN>()?;
        let (kept, rest) = rest.as_chunks::<8>();
        let kept: Vec<u64> = kept.iter().map(|it| u64::from_be_bytes(*it)).collect();
        (rest.is_empty() && kept.is_sorted_by(|a, b| a < b)).then_some(Self {
            before_serial: u64::from_be_bytes(*before_serial),
            passed: Tail::parse(passed, 0)?,
            kept,
        })
    }

    pub(crate) fn read(key: &[u8], value: &[u8]) -> Option<(Pubkey, Self)> {
        Some((key.try_into().ok()?, Self::parse(value)?))
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn 進み具合の初期位置は_どのイベントよりも前にある() {
        let first = Tail::new(u64::MAX, &[0; 32], Slot::new(1, false));
        let erasure = BanErasure::new(2, Vec::new());
        assert!(erasure.passed.to_bytes() < first.to_bytes());
    }

    proptest! {
        #[test]
        fn 残すものを除いて_禁止より前に保存したものだけを対象にする(
            before_serial in 0u64..20,
            kept in prop::collection::vec(0u64..20, 0..8),
            serial in 0u64..20,
            expires: bool,
        ) {
            let erasure = BanErasure::new(before_serial, kept.clone());
            let is_target = serial < before_serial && !kept.contains(&serial);
            prop_assert_eq!(erasure.covers(Slot::new(serial, expires)), is_target);
        }

        #[test]
        fn 進み具合をデコードできる(
            before_serial: u64,
            passed: (u64, [u8; 32], u32),
            kept in prop::collection::vec(any::<u64>(), 0..8),
        ) {
            let (created_at, id, serial) = passed;
            let erasure = BanErasure {
                passed: Tail::new(created_at, &id, Slot::new(serial.into(), false)),
                ..BanErasure::new(before_serial, kept)
            };
            let bytes = erasure.to_bytes();
            prop_assert_eq!(BanErasure::parse(&bytes), Some(erasure));
            prop_assert_eq!(BanErasure::parse(&bytes[..bytes.len() - 1]), None);
            prop_assert_eq!(BanErasure::parse(&[&bytes[..], &[0]].concat()), None);
        }

        #[test]
        fn 任意のバイト列をデコードしてもパニックしない(
            bytes in prop::collection::vec(any::<u8>(), 0..80),
        ) {
            if let Some(erasure) = BanErasure::parse(&bytes) {
                prop_assert_eq!(&erasure.to_bytes()[..], &bytes[..]);
            }
        }
    }
}
