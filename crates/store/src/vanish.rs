use std::collections::HashMap;
use std::ops::Bound;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError, RwLock};

use heed::{RoTxn, RwTxn};
use sabotenic_proto::{Event, EventView, KIND_GIFT_WRAP, KIND_VANISH, Pubkey, hex};

use crate::cleanup::Cleaned;
use crate::gift_wrap::{RECIPIENT_TAG, gift_wrap_recipients, is_gift_wrap_for};
use crate::keys::{Index, Prefix, SHORT_LEN, Short, Slot, TAIL_LEN, Tail, short, tag_key};
use crate::record::Record;
use crate::store::{Dbs, Store};
use crate::write::{Writer, writing_cost};
use crate::{Result, StoreError};

const ENTRIES_PER_UNIT: usize = 8;
const TAGS_PER_UNIT: usize = 16;
const LEAST_SEARCH_BUDGET: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VanishOutcome {
    Accepted,
    Duplicate,
    Expired,
    LimitReached,
    Full,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub struct VanishWritten {
    pub outcome: VanishOutcome,
    pub cleaned: Cleaned,
}

impl VanishWritten {
    fn refused(outcome: VanishOutcome) -> Self {
        Self {
            outcome,
            cleaned: Cleaned {
                has_backlog: true,
                ..Cleaned::default()
            },
        }
    }
}

impl Store {
    pub fn vanish(
        &self,
        request: &Event,
        json: &[u8],
        now: u64,
        budget: usize,
    ) -> Result<VanishWritten> {
        if request.kind != KIND_VANISH {
            return Err(StoreError::NotVanishRequest);
        }
        let written = self
            .try_vanish(request, json, now, budget)
            .or_else(|_| self.try_vanish(request, json, now, 0));
        match written {
            Err(StoreError::MapFull) => Ok(VanishWritten::refused(VanishOutcome::Full)),
            written => written,
        }
    }

    fn try_vanish(
        &self,
        request: &Event,
        json: &[u8],
        now: u64,
        budget: usize,
    ) -> Result<VanishWritten> {
        let mut writer = Writer::begin(self)?;
        let cost = writing_cost(request, json);
        let exceeds_limit = writer.would_exceed_vanish_marks(&request.pubkey)?;
        let outcome = writer.record_vanish_request(request, json, cost, now)?;

        let mut left = budget;
        let mut damaged = 0;
        if outcome == VanishOutcome::Accepted {
            left = left.saturating_sub(cost);
            let search = writer.erase_some(&request.pubkey, left.max(LEAST_SEARCH_BUDGET))?;
            if exceeds_limit && search.found == 0 && !writer.is_erasing(&request.pubkey)? {
                return Ok(VanishWritten::refused(VanishOutcome::LimitReached));
            }
            left = left.saturating_sub(search.spent);
            damaged = search.damaged;
        }
        let mut cleaned = writer.clean(now, left)?;
        cleaned.damaged += damaged;
        writer.commit()?;
        Ok(VanishWritten { outcome, cleaned })
    }
}

#[derive(Debug, Default)]
pub(crate) struct EraseStep {
    pub(crate) spent: usize,
    pub(crate) damaged: u64,
    found: usize,
}

impl Writer<'_> {
    pub(crate) fn has_vanished<E: EventView>(&self, ev: &E) -> Result<bool> {
        if ev.kind() == KIND_VANISH {
            return Ok(false);
        }
        let until = read_vanish_mark(&self.dbs, &self.txn, ev.pubkey())?;
        if until.is_some_and(|until| ev.created_at() <= until) {
            return Ok(true);
        }
        let marks = self.dbs.vanished_wraps;
        Ok(ev.kind() == KIND_GIFT_WRAP && marks.get(&self.txn, &short(ev.id()))?.is_some())
    }

    pub(crate) fn is_wrap_being_erased(&self, ev: &Event, slot: Slot) -> Result<bool> {
        if self.dbs.vanishing.is_empty(&self.txn)? {
            return Ok(false);
        }
        for recipient in gift_wrap_recipients(ev) {
            let Some(value) = self.dbs.vanishing.get(&self.txn, &recipient)? else {
                continue;
            };
            let found = Erasure::read(&self.dbs, &self.txn, &recipient, value)?;
            if found.is_some_and(|(_, erasure)| erasure.covers_wrap(ev.created_at, slot)) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn would_exceed_vanish_marks(&self, pubkey: &Pubkey) -> Result<bool> {
        let marks = self.dbs.vanished;
        Ok(marks.get(&self.txn, pubkey)?.is_none()
            && marks.len(&self.txn)? >= self.limits.vanish_marks)
    }

    fn is_erasing(&self, pubkey: &Pubkey) -> Result<bool> {
        Ok(self.dbs.vanishing.get(&self.txn, pubkey)?.is_some())
    }

    fn record_vanish_request(
        &mut self,
        request: &Event,
        json: &[u8],
        cost: usize,
        now: u64,
    ) -> Result<VanishOutcome> {
        let expiration = request
            .expiration()
            .filter(|_| self.rules.apply_expirations);
        if expiration.is_some_and(|at| at <= now) {
            return Ok(VanishOutcome::Expired);
        }
        let is_stored = self.find(Index::Id, &short(&request.id))?.is_some();
        let known_until = match read_vanish_mark(&self.dbs, &self.txn, &request.pubkey) {
            Err(StoreError::Corrupt(_)) => None,
            known_until => known_until?,
        };
        let covers_more = known_until.is_none_or(|until| until < request.created_at);
        if is_stored && !covers_more {
            return Ok(VanishOutcome::Duplicate);
        }
        if !self.has_room_below(self.limits.deletion_request_pages, cost)? {
            return Ok(VanishOutcome::Full);
        }
        if !is_stored {
            self.insert(request, None, expiration, json)?;
        }
        if covers_more {
            self.start_erasure(&request.pubkey, known_until, request.created_at)?;
        }
        Ok(VanishOutcome::Accepted)
    }

    fn start_erasure(
        &mut self,
        pubkey: &Pubkey,
        known_until: Option<u64>,
        until: u64,
    ) -> Result<()> {
        let since = match self.dbs.vanishing.get(&self.txn, pubkey)? {
            Some(value) => Erasure::parse(value).map_or(0, |unfinished| unfinished.since),
            None => known_until.map_or(0, |known_until| known_until.saturating_add(1)),
        };
        self.dbs
            .vanished
            .put(&mut self.txn, pubkey, &until.to_be_bytes())?;
        self.erasing_changed = true;
        self.save_erasure(pubkey, Some(Erasure::new(since, until, self.next_serial)))
    }

    fn save_erasure(&mut self, pubkey: &Pubkey, erasure: Option<Erasure>) -> Result<()> {
        self.changed = true;
        let vanishing = self.dbs.vanishing;
        let Some(erasure) = erasure else {
            self.erasing_changed = true;
            vanishing.delete(&mut self.txn, pubkey)?;
            return Ok(());
        };
        Ok(vanishing.put(&mut self.txn, pubkey, &erasure.to_bytes())?)
    }

    fn erase_some(&mut self, pubkey: &Pubkey, budget: usize) -> Result<EraseStep> {
        let mut total = EraseStep::default();
        while total.spent < budget {
            let Some(value) = self.dbs.vanishing.get(&self.txn, pubkey)? else {
                break;
            };
            let Some((_, erasure)) = Erasure::read(&self.dbs, &self.txn, pubkey, value)? else {
                break;
            };
            let step = self.erase_step(pubkey, erasure, budget - total.spent)?;
            total.spent = total.spent.saturating_add(step.spent);
            total.damaged += step.damaged;
            total.found += step.found;
        }
        Ok(total)
    }

    pub(crate) fn erase_step(
        &mut self,
        pubkey: &Pubkey,
        erasure: Erasure,
        budget: usize,
    ) -> Result<EraseStep> {
        let (index, prefix) = erasure.stage.range_of(pubkey);
        let start = prefix.key(erasure.passed);
        let end = prefix.key(Tail::oldest(Some(erasure.oldest())));
        let range = (
            Bound::Excluded(start.as_slice()),
            Bound::Included(end.as_slice()),
        );
        let index = self.dbs.index(index);

        let mut next = erasure.next_stage();
        let mut passed = erasure.passed;
        let (mut entries, mut reading) = (0usize, 0usize);
        let mut targets: Vec<Slot> = Vec::new();
        let mut wraps: Vec<Short> = Vec::new();
        let mut damaged: Vec<Vec<u8>> = Vec::new();
        let cost = |entries: usize, reading: usize, targets: usize| {
            (entries / ENTRIES_PER_UNIT)
                .saturating_add(reading)
                .saturating_add(targets.saturating_mul(erasure.stage.cost_per_target()))
        };
        for entry in index.range(&self.txn, &range)? {
            if entries > 0 && cost(entries, reading, targets.len()) >= budget {
                next = Some(Erasure { passed, ..erasure });
                break;
            }
            let (key, value) = entry?;
            entries += 1;
            let Some(tail) = Tail::parse(key, prefix.len()) else {
                damaged.push(key.to_vec());
                continue;
            };
            passed = tail;
            if !erasure.may_be_target(tail.slot, value) {
                continue;
            }
            reading += 1;
            if self.dbs.is_removed(&self.txn, tail.slot)? {
                continue;
            }
            let bytes = self.dbs.events.get(&self.txn, &tail.slot.serial_key())?;
            let is_target = match bytes.map(Record::parse) {
                Some(Ok(rec)) => {
                    reading =
                        reading.saturating_add(erasure.stage.tags_to_read(&rec) / TAGS_PER_UNIT);
                    let is_target = erasure.stage.is_target(&rec, pubkey);
                    if is_target && erasure.stage == Stage::GiftWraps {
                        wraps.push(short(rec.id()));
                    }
                    is_target
                }
                Some(Err(_)) => true,
                None => false,
            };
            if is_target {
                targets.push(tail.slot);
            }
        }

        for key in &damaged {
            index.delete(&mut self.txn, key)?;
        }
        for slot in &targets {
            self.discard(*slot)?;
        }
        for id in &wraps {
            self.dbs.vanished_wraps.put(&mut self.txn, id, &[])?;
        }
        self.save_erasure(pubkey, next)?;
        Ok(EraseStep {
            spent: cost(entries, reading, targets.len()).max(1),
            damaged: damaged.len() as u64,
            found: targets.len(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Authored,
    GiftWraps,
}

impl Stage {
    fn range_of(self, pubkey: &Pubkey) -> (Index, Prefix) {
        match self {
            Self::Authored => (Index::Author, Prefix::author(pubkey)),
            Self::GiftWraps => {
                let recipient = hex::encode(pubkey);
                let key = tag_key(RECIPIENT_TAG, recipient.as_bytes());
                (Index::Tag, Prefix::tag(&key))
            }
        }
    }

    fn cost_per_target(self) -> usize {
        match self {
            Self::Authored => 2,
            Self::GiftWraps => 3,
        }
    }

    fn tags_to_read(self, rec: &Record<'_>) -> usize {
        match self {
            Self::Authored => 0,
            Self::GiftWraps => rec.tag_count(),
        }
    }

    fn is_target(self, rec: &Record<'_>, pubkey: &Pubkey) -> bool {
        match self {
            Self::Authored => rec.pubkey() == pubkey && rec.kind() != KIND_VANISH,
            Self::GiftWraps => is_gift_wrap_for(rec, pubkey),
        }
    }
}

const ERASURE_LEN: usize = 1 + 8 + 8 + 8 + TAIL_LEN;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Erasure {
    stage: Stage,
    since: u64,
    until: u64,
    before_serial: u64,
    passed: Tail,
}

impl Erasure {
    fn new(since: u64, until: u64, before_serial: u64) -> Self {
        Self {
            stage: Stage::Authored,
            since,
            until,
            before_serial,
            passed: Tail::newest(Some(until)),
        }
    }

    fn next_stage(self) -> Option<Self> {
        match self.stage {
            Stage::Authored => Some(Self {
                stage: Stage::GiftWraps,
                ..Self::new(self.since, self.until, self.before_serial)
            }),
            Stage::GiftWraps => None,
        }
    }

    fn oldest(self) -> u64 {
        match self.stage {
            Stage::Authored => self.since,
            Stage::GiftWraps => 0,
        }
    }

    fn covers_wrap(&self, created_at: u64, slot: Slot) -> bool {
        created_at <= self.until && slot.serial() < self.before_serial
    }

    fn may_be_target(&self, slot: Slot, index_value: &[u8]) -> bool {
        let kind = index_value.try_into().map(u16::from_be_bytes);
        match self.stage {
            Stage::Authored => true,
            Stage::GiftWraps => {
                slot.serial() < self.before_serial && kind.is_ok_and(|kind| kind == KIND_GIFT_WRAP)
            }
        }
    }

    fn to_bytes(self) -> [u8; ERASURE_LEN] {
        let mut out = [0; ERASURE_LEN];
        out[0] = match self.stage {
            Stage::Authored => 0,
            Stage::GiftWraps => 1,
        };
        out[1..9].copy_from_slice(&self.since.to_be_bytes());
        out[9..17].copy_from_slice(&self.until.to_be_bytes());
        out[17..25].copy_from_slice(&self.before_serial.to_be_bytes());
        out[25..].copy_from_slice(&self.passed.to_bytes());
        out
    }

    fn parse(bytes: &[u8]) -> Option<Self> {
        let (&stage, rest) = bytes.split_first()?;
        let (since, rest) = rest.split_first_chunk::<8>()?;
        let (until, rest) = rest.split_first_chunk::<8>()?;
        let (before_serial, passed) = rest.split_first_chunk::<8>()?;
        Some(Self {
            stage: match stage {
                0 => Stage::Authored,
                1 => Stage::GiftWraps,
                _ => return None,
            },
            since: u64::from_be_bytes(*since),
            until: u64::from_be_bytes(*until),
            before_serial: u64::from_be_bytes(*before_serial),
            passed: Tail::parse(passed, 0)?,
        })
    }

    pub(crate) fn read(
        dbs: &Dbs,
        txn: &RoTxn<'_>,
        key: &[u8],
        value: &[u8],
    ) -> Result<Option<(Pubkey, Self)>> {
        let Ok(pubkey) = Pubkey::try_from(key) else {
            return Ok(None);
        };
        if let Some(erasure) = Self::parse(value) {
            return Ok(Some((pubkey, erasure)));
        }
        let restarted = match read_vanish_mark(dbs, txn, &pubkey) {
            Ok(until) => until.map(|until| Self::new(0, until, u64::MAX)),
            Err(StoreError::Corrupt(_)) => None,
            Err(error) => return Err(error),
        };
        Ok(restarted.map(|erasure| (pubkey, erasure)))
    }
}

fn read_vanish_mark(dbs: &Dbs, txn: &RoTxn<'_>, pubkey: &Pubkey) -> Result<Option<u64>> {
    let Some(bytes) = dbs.vanished.get(txn, pubkey)? else {
        return Ok(None);
    };
    bytes
        .try_into()
        .map(|until| Some(u64::from_be_bytes(until)))
        .map_err(|_| StoreError::Corrupt("malformed vanish mark"))
}

#[derive(Debug, Default)]
pub(crate) struct ErasingKeys(HashMap<Pubkey, Erasure>);

impl ErasingKeys {
    fn load(dbs: &Dbs, txn: &RoTxn<'_>) -> Result<Self> {
        let mut keys = HashMap::new();
        for entry in dbs.vanishing.iter(txn)? {
            let (key, value) = entry?;
            keys.extend(Erasure::read(dbs, txn, key, value)?);
        }
        Ok(Self(keys))
    }

    pub(crate) fn hides(&self, rec: &Record<'_>, slot: Slot) -> bool {
        let created_at = rec.created_at();
        let by_author = self.0.get(rec.pubkey());
        if rec.kind() != KIND_VANISH && by_author.is_some_and(|it| created_at <= it.until) {
            return true;
        }
        gift_wrap_recipients(rec)
            .filter_map(|recipient| self.0.get(&recipient))
            .any(|by_recipient| by_recipient.covers_wrap(created_at, slot))
    }

    pub(crate) fn hides_slot(&self, dbs: &Dbs, txn: &RoTxn<'_>, slot: Slot) -> Result<bool> {
        let bytes = dbs.events.get(txn, &slot.serial_key())?;
        Ok(bytes
            .and_then(|bytes| Record::parse(bytes).ok())
            .is_some_and(|rec| self.hides(&rec, slot)))
    }
}

#[derive(Debug)]
pub(crate) struct SharedErasingKeys {
    is_any: AtomicBool,
    latest: RwLock<Published>,
}

#[derive(Debug)]
struct Published {
    txn_id: usize,
    keys: Arc<ErasingKeys>,
}

impl SharedErasingKeys {
    pub(crate) fn load(dbs: &Dbs, txn: &RoTxn<'_>) -> Result<Self> {
        let keys = ErasingKeys::load(dbs, txn)?;
        Ok(Self {
            is_any: AtomicBool::new(!keys.0.is_empty()),
            latest: RwLock::new(Published {
                txn_id: txn.id(),
                keys: Arc::new(keys),
            }),
        })
    }

    pub(crate) fn current(&self) -> Option<Arc<ErasingKeys>> {
        if !self.is_any.load(Ordering::Acquire) {
            return None;
        }
        let latest = self.latest.read().unwrap_or_else(PoisonError::into_inner);
        Some(Arc::clone(&latest.keys))
    }

    pub(crate) fn commit(&self, dbs: &Dbs, txn: RwTxn<'_>) -> Result<()> {
        let txn_id = txn.id();
        let keys = ErasingKeys::load(dbs, &txn)?;
        txn.commit()?;
        self.publish(txn_id, keys);
        Ok(())
    }

    fn publish(&self, txn_id: usize, keys: ErasingKeys) {
        let mut latest = self.latest.write().unwrap_or_else(PoisonError::into_inner);
        if txn_id < latest.txn_id {
            return;
        }
        self.is_any.store(!keys.0.is_empty(), Ordering::Release);
        *latest = Published {
            txn_id,
            keys: Arc::new(keys),
        };
    }
}

pub(crate) fn verify_vanish_marks(dbs: &Dbs, txn: &RoTxn<'_>) -> Result<()> {
    for entry in dbs.vanished.iter(txn)? {
        let (key, _) = entry?;
        let pubkey = Pubkey::try_from(key)
            .map_err(|_| StoreError::Corrupt("wrong length of a vanish mark key"))?;
        read_vanish_mark(dbs, txn, &pubkey)?;
    }
    for entry in dbs.vanishing.iter(txn)? {
        let (key, value) = entry?;
        let erasure = Erasure::parse(value).ok_or(StoreError::Corrupt("malformed erasure"))?;
        let mark = dbs.vanished.get(txn, key)?;
        if mark != Some(&erasure.until.to_be_bytes()) {
            return Err(StoreError::Corrupt("erasure without a matching mark"));
        }
    }
    for entry in dbs.vanished_wraps.iter(txn)? {
        let (key, value) = entry?;
        if key.len() != SHORT_LEN || !value.is_empty() {
            return Err(StoreError::Corrupt("malformed mark of an erased gift wrap"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn erasures() -> impl Strategy<Value = Erasure> {
        let stage = prop_oneof![Just(Stage::Authored), Just(Stage::GiftWraps)];
        let passed = (
            any::<u64>(),
            any::<[u8; 32]>(),
            0..u64::MAX >> 1,
            any::<bool>(),
        );
        let range = (any::<u64>(), any::<u64>(), any::<u64>());
        (stage, range, passed).prop_map(|(stage, range, passed)| {
            let (since, until, before_serial) = range;
            let (created_at, id, serial, expires) = passed;
            Erasure {
                stage,
                since,
                until,
                before_serial,
                passed: Tail::new(created_at, &id, Slot::new(serial, expires)),
            }
        })
    }

    #[test]
    fn 消去の段階は本人のイベントから_gift_wrap_の順に進み終わる() {
        let first = Erasure::new(5, 100, 7);
        let second = Erasure {
            passed: Tail::new(50, &[1; 32], Slot::new(1, false)),
            ..first
        }
        .next_stage()
        .unwrap();
        assert_eq!(second.stage, Stage::GiftWraps);
        assert_eq!(
            (second.since, second.until, second.before_serial),
            (5, 100, 7)
        );
        assert_eq!(second.passed, first.passed);
        assert_eq!((first.oldest(), second.oldest()), (5, 0));
        assert_eq!(second.next_stage(), None);
    }

    #[test]
    fn 進み具合の初期位置は対象の先頭より前にある() {
        for until in [0, 100, u64::MAX] {
            let newest = Tail::new(until, &[0; 32], Slot::new(1, false));
            assert!(Erasure::new(0, until, 1).passed.to_bytes() < newest.to_bytes());
        }
    }

    proptest! {
        #[test]
        fn 進み具合をデコードできる(erasure in erasures()) {
            let bytes = erasure.to_bytes();
            prop_assert_eq!(Erasure::parse(&bytes), Some(erasure));
            prop_assert_eq!(Erasure::parse(&bytes[..ERASURE_LEN - 1]), None);
            prop_assert_eq!(Erasure::parse(&[&bytes[..], &[0]].concat()), None);
        }

        #[test]
        fn 任意のバイト列をデコードしてもパニックしない(
            bytes in proptest::collection::vec(any::<u8>(), 0..60),
        ) {
            if let Some(erasure) = Erasure::parse(&bytes) {
                prop_assert_eq!(&erasure.to_bytes()[..], &bytes[..]);
            }
        }
    }
}
