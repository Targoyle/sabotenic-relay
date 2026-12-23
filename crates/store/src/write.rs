use std::hash::{BuildHasher, RandomState};
use std::ops::Bound;

use heed::{PutFlags, RoTxn, RwTxn};
use sabotenic_proto::{
    Event, EventView, Id, KIND_DELETION, KIND_GIFT_WRAP, KIND_VANISH, KindClass, Pubkey, classify,
};

use crate::cleanup::Cleaned;
use crate::gift_wrap::{gift_wrap_recipients, is_gift_wrap_for};
use crate::judge::{AcceptsAll, Consequences, Judge, LedgerEntry, Removal, Stored};
use crate::keys::{
    Index, Mark, MarkKey, SHORT_LEN, Short, Slot, address_key, address_mark_key, id_mark_key,
    index_entries, ledger_key, short, tag_key,
};
use crate::record::{Record, encode};
use crate::store::{
    BYTES_PER_UNIT, Dbs, Limits, META_NEXT_SERIAL, Rules, Store, parse_slot, read_next_serial,
};
use crate::vanish::{SharedErasingKeys, is_being_erased};
use crate::{Result, StoreError};

const FIXED_ENTRIES: usize = 8;
const COST_PER_DELETION_TARGET: usize = 3;
const EVICTION_PROBES: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WriteOutcome {
    Stored,
    Replaced,
    Duplicate,
    Superseded,
    Deleted,
    Vanished,
    VanishLimitReached,
    Expired,
    Ephemeral,
    Full,
}

impl WriteOutcome {
    pub fn is_stored(self) -> bool {
        matches!(self, Self::Stored | Self::Replaced)
    }

    pub fn should_broadcast(self) -> bool {
        self.is_stored() || self == Self::Ephemeral
    }
}

#[derive(Debug, Clone, Copy)]
pub struct WriteItem<'a> {
    event: &'a Event,
    json: &'a [u8],
    asks_to_vanish: bool,
}

impl<'a> WriteItem<'a> {
    pub fn event(event: &'a Event, json: &'a [u8]) -> Self {
        Self {
            event,
            json,
            asks_to_vanish: false,
        }
    }

    pub fn vanish_request(event: &'a Event, json: &'a [u8]) -> Self {
        Self {
            event,
            json,
            asks_to_vanish: true,
        }
    }

    pub fn event_to_store(&self) -> &'a Event {
        self.event
    }

    pub fn asks_to_vanish(&self) -> bool {
        self.asks_to_vanish
    }
}

impl<'a, 'e: 'a, 'j: 'a> From<(&'e Event, &'j [u8])> for WriteItem<'a> {
    fn from((event, json): (&'e Event, &'j [u8])) -> Self {
        Self::event(event, json)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use = "may cover fewer items than given; pass the rest again"]
pub struct Written {
    pub outcomes: Vec<WriteOutcome>,
    pub spent: usize,
    pub cleaned: Cleaned,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use = "may cover fewer items than given; pass the rest again"]
pub struct Judged<R> {
    pub outcomes: Vec<std::result::Result<WriteOutcome, R>>,
    pub spent: usize,
    pub cleaned: Cleaned,
}

impl Store {
    pub fn write_batch<'a, I>(&self, items: I, now: u64, budget: usize) -> Result<Written>
    where
        I: IntoIterator<Item: Into<WriteItem<'a>>, IntoIter: Clone>,
    {
        let judged = self.write_judged_batch(items, now, budget, &mut AcceptsAll)?;
        let Judged {
            outcomes,
            spent,
            cleaned,
        } = judged;
        Ok(Written {
            outcomes: outcomes.into_iter().map(|Ok(outcome)| outcome).collect(),
            spent,
            cleaned,
        })
    }

    pub fn write_judged_batch<'a, I, J>(
        &self,
        items: I,
        now: u64,
        budget: usize,
        judge: &mut J,
    ) -> Result<Judged<J::Refusal>>
    where
        I: IntoIterator<Item: Into<WriteItem<'a>>, IntoIter: Clone>,
        J: Judge,
    {
        let items = items.into_iter().map(Into::into);
        let result = self.write_until_it_fits(items, now, budget, judge);
        let is_stored = |judged: &Judged<J::Refusal>| {
            !matches!(judged.outcomes.as_slice(), [Ok(WriteOutcome::Full)])
        };
        if !result.as_ref().is_ok_and(is_stored) {
            judge.start_over();
        }
        result
    }

    pub fn write_ledger(&self, entries: &[LedgerEntry]) -> Result<()> {
        let mut writer = Writer::begin(self)?;
        writer.write_ledger(entries)?;
        writer.commit()
    }

    fn write_until_it_fits<'a, J: Judge>(
        &self,
        items: impl Iterator<Item = WriteItem<'a>> + Clone,
        now: u64,
        budget: usize,
        judge: &mut J,
    ) -> Result<Judged<J::Refusal>> {
        let mut max_items = usize::MAX;
        let mut clean_too = true;
        loop {
            let mut started = 0;
            let batch = items.clone().take(max_items);
            judge.start_over();
            match self.try_write_batch(batch, now, budget, clean_too, &mut started, judge) {
                Ok(written) => return Ok(written),
                Err(_) if clean_too || started > 1 => {
                    max_items = (started / 2).max(1);
                    clean_too = false;
                }
                Err(StoreError::MapFull) if started == 1 => {
                    return Ok(Judged {
                        outcomes: vec![Ok(WriteOutcome::Full)],
                        spent: 0,
                        cleaned: Cleaned {
                            has_backlog: true,
                            ..Cleaned::default()
                        },
                    });
                }
                Err(error) => return Err(error),
            }
        }
    }

    fn try_write_batch<'a, J: Judge>(
        &self,
        items: impl Iterator<Item = WriteItem<'a>>,
        now: u64,
        budget: usize,
        clean_too: bool,
        started: &mut usize,
        judge: &mut J,
    ) -> Result<Judged<J::Refusal>> {
        let mut writer = Writer::begin(self)?;
        let mut outcomes = Vec::new();
        let mut spent = 0usize;
        for item in items {
            let cost = writing_cost(item.event, item.json);
            if spent > 0 && spent.saturating_add(cost) > budget {
                break;
            }
            *started += 1;
            let left = budget.saturating_sub(spent);
            let (outcome, cost) = writer.write_judged(item, cost, now, left, judge)?;
            spent = spent.saturating_add(cost);
            outcomes.push(outcome);
        }
        let left = if clean_too {
            budget
                .saturating_sub(spent)
                .min(self.limits.cleaning_while_writing)
        } else {
            0
        };
        let cleaned = writer.clean(now, left)?;
        judge.before_commit();
        writer.commit()?;
        Ok(Judged {
            outcomes,
            spent,
            cleaned,
        })
    }
}

pub fn writing_cost(ev: &Event, json: &[u8]) -> usize {
    let mut entries = FIXED_ENTRIES + deletion_targets(ev) * COST_PER_DELETION_TARGET;
    let mut bytes = json.len();
    for (_, value) in ev.indexed_tags() {
        entries += 1;
        bytes = bytes.saturating_add(value.len());
    }
    entries + bytes / BYTES_PER_UNIT
}

pub(crate) fn units_of(entry: &LedgerEntry) -> usize {
    1 + entry.value.as_ref().map_or(0, Vec::len) / BYTES_PER_UNIT
}

pub(crate) fn deletion_targets(ev: &Event) -> usize {
    if ev.kind != KIND_DELETION {
        return 0;
    }
    ev.tags
        .iter()
        .filter(|tag| matches!(tag.first().map(String::as_str), Some("e" | "a")))
        .count()
}

pub(crate) struct Writer<'s> {
    pub(crate) dbs: Dbs,
    pub(crate) txn: RwTxn<'s>,
    pub(crate) changed: bool,
    pub(crate) erasing_changed: bool,
    pub(crate) limits: Limits,
    pub(crate) rules: Rules,
    erasing: &'s SharedErasingKeys,
    used_pages: Option<u64>,
    pub(crate) next_serial: u64,
    record: Vec<u8>,
}

impl<'s> Writer<'s> {
    pub(crate) fn begin(store: &'s Store) -> Result<Self> {
        let txn = store.env.write_txn()?;
        let next_serial = read_next_serial(&store.dbs, &txn)?;
        Ok(Self {
            dbs: store.dbs,
            txn,
            changed: false,
            erasing_changed: false,
            limits: store.limits,
            rules: store.rules,
            erasing: &store.erasing,
            used_pages: None,
            next_serial,
            record: Vec::new(),
        })
    }

    pub(crate) fn commit(mut self) -> Result<()> {
        if !self.changed {
            self.txn.abort();
            return Ok(());
        }
        self.dbs.meta.put(
            &mut self.txn,
            META_NEXT_SERIAL,
            &self.next_serial.to_be_bytes(),
        )?;
        if self.erasing_changed {
            return self.erasing.commit(&self.dbs, self.txn);
        }
        Ok(self.txn.commit()?)
    }

    fn write_judged<J: Judge>(
        &mut self,
        item: WriteItem<'_>,
        cost: usize,
        now: u64,
        budget: usize,
        judge: &mut J,
    ) -> Result<(std::result::Result<WriteOutcome, J::Refusal>, usize)> {
        let stored = Stored {
            dbs: &self.dbs,
            txn: &self.txn,
        };
        let consequences = match judge.judge(item, &stored) {
            Ok(consequences) => consequences,
            Err(refusal) => return Ok((Err(refusal), 1)),
        };
        let WriteItem {
            event,
            json,
            asks_to_vanish,
        } = item;
        let added_cost = consequences.cost();
        if added_cost > 0 && !self.has_room(asks_to_vanish, cost.saturating_add(added_cost))? {
            return Ok((Ok(WriteOutcome::Full), 1));
        }
        let (outcome, searched) = if asks_to_vanish {
            let left = budget.saturating_sub(cost);
            self.accept_vanish_request(event, json, cost, now, left)?
        } else {
            (self.write(event, json, cost, now)?, 0)
        };
        let has_read_all_tags = outcome.is_stored() || event.kind == KIND_GIFT_WRAP;
        let spent = searched.saturating_add(if has_read_all_tags { cost } else { 1 });
        if !outcome.is_stored() {
            return Ok((Ok(outcome), spent));
        }
        self.apply(&consequences, event, now)?;
        judge.note_stored(consequences);
        Ok((Ok(outcome), spent.saturating_add(added_cost)))
    }

    fn apply(&mut self, consequences: &Consequences, cause: &Event, now: u64) -> Result<()> {
        self.write_ledger(&consequences.entries)?;
        for addition in &consequences.additions {
            let (event, json) = (&addition.event, addition.json.as_slice());
            let cost = writing_cost(event, json);
            if !self.write(event, json, cost, now)?.is_stored() {
                return Err(StoreError::Incomplete);
            }
        }
        for removal in &consequences.removals {
            match removal {
                Removal::Event(id) => self.remove_for_author(id, cause.created_at)?,
                Removal::Address {
                    kind,
                    pubkey,
                    identifier,
                } => {
                    if let Some(address) = address_key(*kind, pubkey, identifier) {
                        let found = self.find(Index::Replaceable, &address)?;
                        self.discard_if(found, |rec| {
                            rec.kind() == *kind && rec.pubkey() == pubkey
                        })?;
                    }
                }
            }
        }
        Ok(())
    }

    fn write_ledger(&mut self, entries: &[LedgerEntry]) -> Result<()> {
        for LedgerEntry { topic, name, value } in entries {
            let key = ledger_key(&tag_key(topic.0, &topic.1), name);
            match value {
                Some(value) => self.dbs.ledger.put(&mut self.txn, &key, value)?,
                None => {
                    self.dbs.ledger.delete(&mut self.txn, &key)?;
                }
            }
            self.changed = true;
        }
        Ok(())
    }

    fn remove_for_author(&mut self, id: &Id, requested_at: u64) -> Result<()> {
        let Some(slot) = self.find(Index::Id, &short(id))? else {
            return Ok(());
        };
        let author = match read_record(&self.dbs, &self.txn, slot) {
            Ok(record) if is_being_erased(&self.dbs, &self.txn, &record, slot)? => return Ok(()),
            Ok(record) => *record.pubkey(),
            Err(StoreError::Corrupt(_)) => return Ok(()),
            Err(error) => return Err(error),
        };
        if self.discard_if(Some(slot), |rec| rec.id() == id)? {
            self.mark(&id_mark_key(id, &author), true, requested_at, &author)?;
        }
        Ok(())
    }

    pub(crate) fn refuse_from_now_on(&mut self, slot: Slot) -> Result<()> {
        let record = read_record(&self.dbs, &self.txn, slot)?;
        let (id, author) = (*record.id(), *record.pubkey());
        let (created_at, address) = (record.created_at(), record.address().copied());
        self.mark(&id_mark_key(&id, &author), true, created_at, &author)?;
        if let Some(address) = address {
            self.mark(&address_mark_key(&address), true, created_at, &author)?;
        }
        Ok(())
    }

    fn write(&mut self, ev: &Event, json: &[u8], cost: usize, now: u64) -> Result<WriteOutcome> {
        let expiration = ev.expiration().filter(|_| self.rules.apply_expirations);
        if expiration.is_some_and(|at| at <= now) {
            return Ok(WriteOutcome::Expired);
        }
        if classify(ev.kind) == KindClass::Ephemeral {
            return Ok(WriteOutcome::Ephemeral);
        }
        if self.has_vanished(ev)? {
            return Ok(WriteOutcome::Vanished);
        }
        let stored = self.find(Index::Id, &short(&ev.id))?;
        if let Some(slot) = stored {
            if self.is_wrap_being_erased(ev, slot)? {
                return Ok(WriteOutcome::Vanished);
            }
            if !self.is_erased_by_ban(&ev.pubkey, slot)? {
                return Ok(WriteOutcome::Duplicate);
            }
        }

        let address = address_key(ev.kind, &ev.pubkey, ev.d_tag());
        let applies_deletions = self.rules.apply_deletion_requests;
        let requests_deletion = applies_deletions && ev.kind == KIND_DELETION;
        if applies_deletions && self.was_deleted(ev, address.as_ref())? {
            return Ok(WriteOutcome::Deleted);
        }

        let old = match &address {
            Some(address) => self.find(Index::Replaceable, address)?,
            None => None,
        };
        let mut outcome = WriteOutcome::Stored;
        if let Some(slot) = old {
            let old = read_record(&self.dbs, &self.txn, slot)?;
            let is_same_address = old.pubkey() == &ev.pubkey && old.kind() == ev.kind;
            let old_wins = (ev.created_at, old.id()) < (old.created_at(), &ev.id);
            let old_is_gone = old.is_expired(now)
                || is_same_address
                    && (self.is_erased_by_ban(old.pubkey(), slot)? || self.has_vanished(&old)?);
            if !is_same_address || !old_is_gone && old_wins {
                return Ok(WriteOutcome::Superseded);
            }
            if !old_is_gone {
                outcome = WriteOutcome::Replaced;
            }
        }

        if !self.has_room(requests_deletion, cost)? {
            return Ok(WriteOutcome::Full);
        }
        for slot in [stored, old].into_iter().flatten() {
            self.discard(slot)?;
        }
        self.insert(ev, address.as_ref(), expiration, json)?;
        if requests_deletion {
            self.apply_deletion_request(ev)?;
        }
        Ok(outcome)
    }

    fn has_room(&mut self, requests_deletion: bool, cost: usize) -> Result<bool> {
        let limit = if requests_deletion {
            self.limits.deletion_request_pages
        } else {
            self.limits.save_pages
        };
        self.has_room_below(limit, cost)
    }

    pub(crate) fn has_room_below(&mut self, limit: u64, cost: usize) -> Result<bool> {
        let after = |used: u64| used.saturating_add(cost as u64);
        let known = self.used_pages.map(after).filter(|used| *used <= limit);
        let used = match known {
            Some(used) => used,
            None => after(self.dbs.used_pages(&self.txn)?),
        };
        self.used_pages = Some(used);
        Ok(used <= limit)
    }

    pub(crate) fn insert(
        &mut self,
        ev: &Event,
        address: Option<&Short>,
        expiration: Option<u64>,
        json: &[u8],
    ) -> Result<()> {
        encode(&mut self.record, ev, address, expiration, json)?;
        let slot = Slot::new(self.next_serial, expiration.is_some());
        self.dbs.events.put_with_flags(
            &mut self.txn,
            PutFlags::APPEND,
            &slot.serial_key(),
            &self.record,
        )?;
        self.next_serial += 1;
        self.changed = true;

        for entry in index_entries(ev, address, expiration, slot) {
            self.dbs
                .index(entry.index)
                .put(&mut self.txn, entry.key.as_slice(), entry.value())?;
        }
        Ok(())
    }

    pub(crate) fn find(&self, index: Index, key: &Short) -> Result<Option<Slot>> {
        let Some(bytes) = self.dbs.index(index).get(&self.txn, key)? else {
            return Ok(None);
        };
        let slot = parse_slot(bytes)?;
        let is_removed = self.dbs.is_removed(&self.txn, slot)?;
        Ok((!is_removed).then_some(slot))
    }

    fn was_deleted(&self, ev: &Event, address: Option<&Short>) -> Result<bool> {
        match ev.kind {
            KIND_VANISH => Ok(false),
            KIND_DELETION => {
                let mark = self.deletion_mark(&id_mark_key(&ev.id, &ev.pubkey), &ev.pubkey)?;
                Ok(mark.is_some_and(|mark| mark.has_removed))
            }
            _ => self.has_deletion_request(ev, address),
        }
    }

    fn has_deletion_request(&self, ev: &Event, address: Option<&Short>) -> Result<bool> {
        let by_id = id_mark_key(&ev.id, &ev.pubkey);
        if self.deletion_mark(&by_id, &ev.pubkey)?.is_some() {
            return Ok(true);
        }
        for recipient in gift_wrap_recipients(ev) {
            let by_recipient = id_mark_key(&ev.id, &recipient);
            if self.deletion_mark(&by_recipient, &recipient)?.is_some() {
                return Ok(true);
            }
        }
        let Some(address) = address else {
            return Ok(false);
        };
        let mark = self.deletion_mark(&address_mark_key(address), &ev.pubkey)?;
        Ok(mark.is_some_and(|mark| ev.created_at <= mark.requested_at))
    }

    fn deletion_mark(&self, key: &MarkKey, requester: &Pubkey) -> Result<Option<Mark>> {
        let Some(bytes) = self.dbs.deleted.get(&self.txn, key)? else {
            return Ok(None);
        };
        let mark =
            Mark::parse(bytes).ok_or(StoreError::Corrupt("malformed deletion mark value"))?;
        Ok((mark.requester == short(requester)).then_some(mark))
    }

    fn apply_deletion_request(&mut self, request: &Event) -> Result<()> {
        let kept_kinds = self.rules.kinds_kept_by_authors_requests;
        let can_be_deleted = |kind| can_be_deleted(kind) && !kept_kinds.contains(&kind);
        for tag in &request.tags {
            let [name, value, ..] = tag.as_slice() else {
                continue;
            };
            match name.as_str() {
                "e" => {
                    if let Some(id) = parse_hex32(value) {
                        let found = self.find(Index::Id, &short(&id))?;
                        let has_removed = self.discard_if(found, |rec| {
                            let is_requested_by_owner = rec.pubkey() == &request.pubkey
                                || is_gift_wrap_for(rec, &request.pubkey);
                            rec.id() == &id && is_requested_by_owner && can_be_deleted(rec.kind())
                        })?;
                        self.mark(
                            &id_mark_key(&id, &request.pubkey),
                            has_removed,
                            request.created_at,
                            &request.pubkey,
                        )?;
                    }
                }
                "a" => {
                    if let Some((kind, address)) = parse_address(value, &request.pubkey) {
                        let found = self.find(Index::Replaceable, &address)?;
                        let has_removed = self.discard_if(found, |rec| {
                            rec.kind() == kind
                                && rec.pubkey() == &request.pubkey
                                && rec.created_at() <= request.created_at
                        })?;
                        self.mark(
                            &address_mark_key(&address),
                            has_removed,
                            request.created_at,
                            &request.pubkey,
                        )?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn discard_if(
        &mut self,
        slot: Option<Slot>,
        is_target: impl Fn(&Record<'_>) -> bool,
    ) -> Result<bool> {
        let Some(slot) = slot else {
            return Ok(false);
        };
        match read_record(&self.dbs, &self.txn, slot) {
            Ok(rec) if is_target(&rec) => {}
            Ok(_) | Err(StoreError::Corrupt(_)) => return Ok(false),
            Err(error) => return Err(error),
        }
        self.discard(slot)?;
        Ok(true)
    }

    fn mark(
        &mut self,
        key: &MarkKey,
        has_removed: bool,
        requested_at: u64,
        requester: &Pubkey,
    ) -> Result<()> {
        let mark = Mark {
            has_removed,
            requested_at,
            requester: short(requester),
        };
        let old = self.dbs.deleted.get(&self.txn, key)?;
        let is_new = old.is_none();
        let mark = match old.and_then(Mark::parse) {
            Some(old) if old.requester != mark.requester => return Ok(()),
            Some(old) => old.merge(mark),
            None => mark,
        };
        if is_new
            && !has_removed
            && self.dbs.deleted.len(&self.txn)? >= self.limits.deletion_marks
            && !self.evict_unused_mark(key[0])?
        {
            return Ok(());
        }
        self.dbs.deleted.put(&mut self.txn, key, &mark.to_bytes())?;
        Ok(())
    }

    fn evict_unused_mark(&mut self, target: u8) -> Result<bool> {
        let mut start = [0; 1 + SHORT_LEN];
        start[0] = target;
        start[1..9].copy_from_slice(&RandomState::new().hash_one(target).to_be_bytes());
        let range = (Bound::Included(&start[..]), Bound::Unbounded);
        let mut unused = None;
        for entry in self
            .dbs
            .deleted
            .range(&self.txn, &range)?
            .take(EVICTION_PROBES)
        {
            let (key, value) = entry?;
            if Mark::parse(value).is_none_or(|mark| !mark.has_removed) {
                unused = Some(key.to_vec());
                break;
            }
        }
        match unused {
            Some(key) => Ok(self.dbs.deleted.delete(&mut self.txn, &key)?),
            None => Ok(false),
        }
    }
}

fn can_be_deleted(kind: u16) -> bool {
    kind != KIND_DELETION && kind != KIND_VANISH
}

pub(crate) fn read_record<'t>(dbs: &Dbs, txn: &'t RoTxn<'_>, slot: Slot) -> Result<Record<'t>> {
    let bytes = dbs
        .events
        .get(txn, &slot.serial_key())?
        .ok_or(StoreError::Corrupt(
            "index entry points to a missing record",
        ))?;
    Record::parse(bytes)
}

fn parse_hex32(text: &str) -> Option<[u8; 32]> {
    fn digit(c: u8) -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            _ => None,
        }
    }
    let (pairs, rest) = text.as_bytes().as_chunks::<2>();
    if pairs.len() != 32 || !rest.is_empty() {
        return None;
    }
    let mut out = [0; 32];
    for (byte, &[high, low]) in out.iter_mut().zip(pairs) {
        *byte = digit(high)? << 4 | digit(low)?;
    }
    Some(out)
}

fn parse_address(text: &str, requester: &Pubkey) -> Option<(u16, Short)> {
    let mut parts = text.splitn(3, ':');
    let (kind, pubkey, d) = (parts.next()?, parts.next()?, parts.next()?);
    if !kind.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let kind = kind.parse().ok()?;
    if parse_hex32(pubkey)? != *requester {
        return None;
    }
    if classify(kind) == KindClass::Replaceable && !d.is_empty() {
        return None;
    }
    Some((kind, address_key(kind, requester, d)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 小文字16進数_64_文字のみを受け付ける() {
        assert_eq!(parse_hex32(&"0f".repeat(32)), Some([0x0f; 32]));
        assert_eq!(parse_hex32(&"0F".repeat(32)), None);
        assert_eq!(parse_hex32(&"0f".repeat(31)), None);
        assert_eq!(parse_hex32(&format!("{}0", "0f".repeat(32))), None);
        assert_eq!(parse_hex32(&"あ".repeat(22)), None);
        assert_eq!(parse_hex32(""), None);
    }

    #[test]
    fn a_タグの値をパースする() {
        let pk = [0xab; 32];
        let hex = "ab".repeat(32);
        let parse = |text: String| parse_address(&text, &pk);
        let address = |kind, d| address_key(kind, &pk, d).map(|key| (kind, key));
        assert_eq!(parse(format!("30023:{hex}:x")), address(30023, "x"));
        assert_eq!(parse(format!("30023:{hex}:a:b")), address(30023, "a:b"));
        assert_eq!(parse(format!("30023:{hex}:")), address(30023, ""));
        assert_eq!(parse(format!("10002:{hex}:")), address(10002, ""));

        assert_eq!(parse(format!("10002:{hex}:x")), None);
        assert_eq!(parse(format!("30023:{hex}")), None);
        assert_eq!(parse(format!("1:{hex}:")), None);
        assert_eq!(parse(format!("+30023:{hex}:x")), None);
        assert_eq!(parse(format!("99999:{hex}:x")), None);
        assert_eq!(parse(format!(":{hex}:x")), None);
        assert_eq!(parse(format!("30023:{}:x", "cd".repeat(32))), None);
        assert_eq!(parse("30023::x".to_string()), None);
        assert_eq!(parse(String::new()), None);
    }
}
