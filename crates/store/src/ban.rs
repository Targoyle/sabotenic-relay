use sabotenic_proto::{EventView, Id, Pubkey};

use crate::Result;
use crate::keys::{Index, Prefix, Tail, short};
use crate::record::Record;
use crate::store::Store;
use crate::write::Writer;

impl Store {
    pub fn erase_event(&self, id: &Id) -> Result<bool> {
        let mut writer = Writer::begin(self)?;
        let slot = writer.find(Index::Id, &short(id))?;
        if let Some(slot) = slot {
            writer.discard(slot)?;
        }
        writer.commit()?;
        Ok(slot.is_some())
    }

    pub fn erase_author(&self, pubkey: &Pubkey, kept: &[Id]) -> Result<bool> {
        let mut writer = Writer::begin(self)?;
        let prefix = Prefix::author(pubkey);
        let mut slots = Vec::new();
        for entry in writer.dbs.index(Index::Author).iter(&writer.txn)? {
            let (key, _) = entry?;
            let Some(tail) = Tail::parse(key, prefix.len()) else {
                continue;
            };
            let bytes = writer
                .dbs
                .events
                .get(&writer.txn, &tail.slot.serial_key())?;
            if let Some(Ok(rec)) = bytes.map(Record::parse)
                && rec.pubkey() == pubkey
                && !kept.contains(rec.id())
            {
                slots.push(tail.slot);
            }
        }
        for slot in &slots {
            writer.discard(*slot)?;
        }
        writer.commit()?;
        Ok(!slots.is_empty())
    }
}
