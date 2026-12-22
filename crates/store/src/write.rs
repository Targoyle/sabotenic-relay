use heed::{PutFlags, RoTxn, RwTxn};
use sabotenic_proto::{Event, EventView, Id, KIND_DELETION, KindClass, Pubkey, classify};

use crate::keys::{
    Index, Short, Slot, address_key, deleted_id_key, for_each_index_entry, parse_expiration_key,
    short,
};
use crate::record::{Record, encode};
use crate::store::{Dbs, META_NEXT_SERIAL, Store, read_next_serial};
use crate::{Result, StoreError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WriteOutcome {
    Stored,
    Replaced,
    Duplicate,
    Superseded,
    Deleted,
    Expired,
    Ephemeral,
}

impl WriteOutcome {
    pub fn is_stored(self) -> bool {
        matches!(self, Self::Stored | Self::Replaced)
    }

    pub fn should_broadcast(self) -> bool {
        self.is_stored() || self == Self::Ephemeral
    }
}

impl Store {
    pub fn write_batch<'a>(
        &self,
        items: impl IntoIterator<Item = (&'a Event, &'a [u8])>,
        now: u64,
    ) -> Result<Vec<WriteOutcome>> {
        let mut writer = Writer::begin(self)?;
        let outcomes = items
            .into_iter()
            .map(|(ev, json)| writer.write(ev, json, now))
            .collect::<Result<Vec<_>>>()?;
        writer.commit()?;
        Ok(outcomes)
    }

    pub fn sweep_expired(&self, now: u64, max: usize) -> Result<usize> {
        let mut writer = Writer::begin(self)?;
        let mut due = Vec::new();
        for entry in self
            .dbs
            .index(Index::Expiration)
            .iter(&writer.txn)?
            .take(max)
        {
            let (key, _) = entry?;
            let (expiration, slot) = parse_expiration_key(key)
                .ok_or(StoreError::Corrupt("期限の索引のキーの長さが合わない"))?;
            if expiration > now {
                break;
            }
            due.push(slot);
        }
        for &slot in &due {
            writer.remove(slot)?;
        }
        writer.commit()?;
        Ok(due.len())
    }
}

struct Writer<'s> {
    dbs: Dbs,
    txn: RwTxn<'s>,
    next_serial: u64,
    changed: bool,
    record: Vec<u8>,
}

impl<'s> Writer<'s> {
    fn begin(store: &'s Store) -> Result<Self> {
        let txn = store.env.write_txn()?;
        let next_serial = read_next_serial(&store.dbs, &txn)?;
        Ok(Self {
            dbs: store.dbs,
            txn,
            next_serial,
            changed: false,
            record: Vec::new(),
        })
    }

    fn commit(mut self) -> Result<()> {
        if !self.changed {
            self.txn.abort();
            return Ok(());
        }
        self.dbs.meta.put(
            &mut self.txn,
            META_NEXT_SERIAL,
            &self.next_serial.to_be_bytes(),
        )?;
        Ok(self.txn.commit()?)
    }

    fn write(&mut self, ev: &Event, json: &[u8], now: u64) -> Result<WriteOutcome> {
        if ev.expiration().is_some_and(|at| at <= now) {
            return Ok(WriteOutcome::Expired);
        }
        if classify(ev.kind) == KindClass::Ephemeral {
            return Ok(WriteOutcome::Ephemeral);
        }
        let by_id = self.dbs.index(Index::Id);
        if by_id.get(&self.txn, &short(&ev.id))?.is_some() {
            return Ok(WriteOutcome::Duplicate);
        }

        let address = address_key(ev.kind, &ev.pubkey, ev.d_tag());
        if ev.kind != KIND_DELETION && self.has_deletion_request(ev, address.as_ref())? {
            return Ok(WriteOutcome::Deleted);
        }

        let mut outcome = WriteOutcome::Stored;
        if let Some(address) = &address
            && let Some(slot) = self.find(Index::Replaceable, address)?
        {
            let old = read_record(&self.dbs, &self.txn, slot)?;
            if !old.is_expired(now) {
                let old_wins = (ev.created_at, old.id()) < (old.created_at(), &ev.id);
                if old_wins {
                    return Ok(WriteOutcome::Superseded);
                }
                outcome = WriteOutcome::Replaced;
            }
            self.remove(slot)?;
        }

        self.insert(ev, address.as_ref(), json)?;
        if ev.kind == KIND_DELETION {
            self.apply_deletion_request(ev)?;
        }
        Ok(outcome)
    }

    fn insert(&mut self, ev: &Event, address: Option<&Short>, json: &[u8]) -> Result<()> {
        encode(&mut self.record, ev, address, json)?;
        let expiration = ev.expiration();
        let slot = Slot::new(self.next_serial, expiration.is_some());
        self.dbs.events.put_with_flags(
            &mut self.txn,
            PutFlags::APPEND,
            &slot.serial_key(),
            &self.record,
        )?;
        self.next_serial += 1;
        self.changed = true;

        let (dbs, txn) = (&self.dbs, &mut self.txn);
        for_each_index_entry(ev, address, expiration, slot, |index, key, value| {
            Ok(dbs.index(index).put(txn, key, value)?)
        })
    }

    fn remove(&mut self, slot: Slot) -> Result<()> {
        let rec = read_record(&self.dbs, &self.txn, slot)?;
        rec.check_tags()?;
        let mut keys: Vec<(Index, Vec<u8>)> = Vec::new();
        for_each_index_entry(
            &rec,
            rec.address(),
            rec.expiration(),
            slot,
            |index, key, _| {
                keys.push((index, key.to_vec()));
                Ok(())
            },
        )?;
        self.changed = true;
        for (index, key) in &keys {
            self.dbs.index(*index).delete(&mut self.txn, key)?;
        }
        self.dbs.events.delete(&mut self.txn, &slot.serial_key())?;
        Ok(())
    }

    fn find(&self, index: Index, key: &Short) -> Result<Option<Slot>> {
        self.dbs
            .index(index)
            .get(&self.txn, key)?
            .map(|bytes| {
                Slot::from_bytes(bytes).ok_or(StoreError::Corrupt("索引の値の長さが合わない"))
            })
            .transpose()
    }

    fn has_deletion_request(&self, ev: &Event, address: Option<&Short>) -> Result<bool> {
        let mark = deleted_id_key(&ev.id, &ev.pubkey);
        if self.dbs.deleted.get(&self.txn, &mark)?.is_some() {
            return Ok(true);
        }
        let Some(address) = address else {
            return Ok(false);
        };
        let until = self.deleted_until(address)?;
        Ok(until.is_some_and(|until| ev.created_at <= until))
    }

    fn deleted_until(&self, address: &Short) -> Result<Option<u64>> {
        self.dbs
            .deleted
            .get(&self.txn, address)?
            .map(|bytes| {
                bytes
                    .try_into()
                    .map(u64::from_be_bytes)
                    .map_err(|_| StoreError::Corrupt("削除の印の値の長さが合わない"))
            })
            .transpose()
    }

    fn apply_deletion_request(&mut self, request: &Event) -> Result<()> {
        for tag in &request.tags {
            let [name, value, ..] = tag.as_slice() else {
                continue;
            };
            match name.as_str() {
                "e" => {
                    if let Some(id) = parse_hex32(value) {
                        self.delete_by_id(&id, request)?;
                    }
                }
                "a" => {
                    if let Some(address) = parse_address(value, &request.pubkey) {
                        self.delete_by_address(&address, request)?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn delete_by_id(&mut self, id: &Id, request: &Event) -> Result<()> {
        let mark = deleted_id_key(id, &request.pubkey);
        self.dbs.deleted.put(&mut self.txn, &mark, &[])?;
        let Some(slot) = self.find(Index::Id, &short(id))? else {
            return Ok(());
        };
        let target = read_record(&self.dbs, &self.txn, slot)?;
        if target.id() == id && target.pubkey() == &request.pubkey && target.kind() != KIND_DELETION
        {
            self.remove(slot)?;
        }
        Ok(())
    }

    fn delete_by_address(&mut self, address: &Short, request: &Event) -> Result<()> {
        let until = self
            .deleted_until(address)?
            .map_or(request.created_at, |until| until.max(request.created_at));
        self.dbs
            .deleted
            .put(&mut self.txn, address, &until.to_be_bytes())?;
        let Some(slot) = self.find(Index::Replaceable, address)? else {
            return Ok(());
        };
        let target = read_record(&self.dbs, &self.txn, slot)?;
        if target.created_at() <= request.created_at {
            self.remove(slot)?;
        }
        Ok(())
    }
}

fn read_record<'t>(dbs: &Dbs, txn: &'t RoTxn<'_>, slot: Slot) -> Result<Record<'t>> {
    let bytes = dbs
        .events
        .get(txn, &slot.serial_key())?
        .ok_or(StoreError::Corrupt("索引の指す記録が無い"))?;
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

fn parse_address(text: &str, requester: &Pubkey) -> Option<Short> {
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
    address_key(kind, requester, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 小文字の_16_進数_64_文字だけを読む() {
        assert_eq!(parse_hex32(&"0f".repeat(32)), Some([0x0f; 32]));
        assert_eq!(parse_hex32(&"0F".repeat(32)), None);
        assert_eq!(parse_hex32(&"0f".repeat(31)), None);
        assert_eq!(parse_hex32(&format!("{}0", "0f".repeat(32))), None);
        assert_eq!(parse_hex32(&"あ".repeat(22)), None);
        assert_eq!(parse_hex32(""), None);
    }

    #[test]
    fn a_タグの値を読む() {
        let pk = [0xab; 32];
        let hex = "ab".repeat(32);
        let parse = |text: String| parse_address(&text, &pk);
        assert_eq!(
            parse(format!("30023:{hex}:x")),
            address_key(30023, &pk, "x")
        );
        assert_eq!(
            parse(format!("30023:{hex}:a:b")),
            address_key(30023, &pk, "a:b")
        );
        assert_eq!(parse(format!("30023:{hex}:")), address_key(30023, &pk, ""));
        assert_eq!(parse(format!("10002:{hex}:")), address_key(10002, &pk, ""));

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
