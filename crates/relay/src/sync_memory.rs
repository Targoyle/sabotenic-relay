use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::admission::SourceKey;
use crate::client_address::Source;
use crate::load::{ConnectionLoad, Load, SourceLoad};

fn up_to(max_bytes: usize) -> Load {
    Load::of_bytes(match max_bytes {
        0 => usize::MAX,
        max => max,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryFull {
    OfRelay,
    OfSource,
}

#[derive(Debug)]
struct SourceUse {
    shares: usize,
    load: SourceLoad,
}

#[derive(Debug)]
pub struct SyncMemory {
    of_relay: SourceLoad,
    max_per_source: usize,
    per_source: Mutex<HashMap<SourceKey, SourceUse>>,
}

impl SyncMemory {
    pub fn new(max: usize, max_per_source: usize) -> Arc<Self> {
        Arc::new(Self {
            of_relay: SourceLoad::with_limit(up_to(max)),
            max_per_source,
            per_source: Mutex::default(),
        })
    }

    pub fn share_for(self: &Arc<Self>, source: Source) -> SyncShare {
        let source = SourceKey::from(source);
        let mut sources = self.sources();
        let of_source = sources.entry(source).or_insert_with(|| SourceUse {
            shares: 0,
            load: SourceLoad::with_limit(up_to(self.max_per_source)),
        });
        of_source.shares += 1;
        SyncShare {
            of_relay: ConnectionLoad::new(self.of_relay.clone()),
            of_source: ConnectionLoad::new(of_source.load.clone()),
            source,
            memory: Arc::clone(self),
        }
    }

    #[cfg(test)]
    pub fn used(&self) -> usize {
        self.of_relay.used().bytes
    }

    fn sources(&self) -> MutexGuard<'_, HashMap<SourceKey, SourceUse>> {
        self.per_source
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Debug)]
pub struct SyncShare {
    of_relay: ConnectionLoad,
    of_source: ConnectionLoad,
    source: SourceKey,
    memory: Arc<SyncMemory>,
}

impl SyncShare {
    pub fn resize(&mut self, bytes: usize) -> Result<(), MemoryFull> {
        let held = self.of_relay.used().bytes;
        let Some(growth) = bytes.checked_sub(held) else {
            let freed = Load::of_bytes(held - bytes);
            self.of_relay.give_back(freed);
            self.of_source.give_back(freed);
            return Ok(());
        };
        let growth = Load::of_bytes(growth);
        if self.of_source.try_add(growth).is_err() {
            return Err(MemoryFull::OfSource);
        }
        if self.of_relay.try_add(growth).is_err() {
            self.of_source.give_back(growth);
            return Err(MemoryFull::OfRelay);
        }
        Ok(())
    }
}

impl Drop for SyncShare {
    fn drop(&mut self) {
        if let Entry::Occupied(mut entry) = self.memory.sources().entry(self.source) {
            entry.get_mut().shares -= 1;
            if entry.get().shares == 0 {
                entry.remove();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use super::*;

    fn ip(text: &str) -> Source {
        text.parse::<IpAddr>().unwrap().into()
    }

    #[test]
    fn 同じ接続元の同期は_上限を共有する() {
        let memory = SyncMemory::new(100, 10);
        let mut first = memory.share_for(ip("2001:db8:1:2::1"));
        let mut second = memory.share_for(ip("2001:db8:1:2::2"));
        let mut other = memory.share_for(ip("2001:db8:1:3::1"));
        assert_eq!(first.resize(7), Ok(()));
        assert_eq!(second.resize(4), Err(MemoryFull::OfSource));
        assert_eq!(second.resize(3), Ok(()));
        assert_eq!(other.resize(10), Ok(()));
        assert_eq!(memory.used(), 20);
        assert_eq!(first.resize(6), Ok(()));
        assert_eq!(second.resize(4), Ok(()));
        assert_eq!(first.resize(7), Err(MemoryFull::OfSource));
        assert_eq!(memory.used(), 20);
        drop(first);
        assert_eq!(second.resize(10), Ok(()));
        assert_eq!(memory.used(), 20);
    }

    #[test]
    fn 全体の上限を超える分は_接続元の分も含めて計上しない() {
        let memory = SyncMemory::new(10, 8);
        let mut first = memory.share_for(ip("192.0.2.1"));
        let mut second = memory.share_for(ip("192.0.2.2"));
        assert_eq!(first.resize(8), Ok(()));
        assert_eq!(second.resize(8), Err(MemoryFull::OfRelay));
        assert_eq!(second.resize(2), Ok(()));
        drop(first);
        assert_eq!(second.resize(8), Ok(()));
        assert_eq!(memory.used(), 8);
    }

    #[test]
    fn すべて手放すと_接続元の記録も消える() {
        let memory = SyncMemory::new(100, 0);
        let mut shares = ["192.0.2.1", "192.0.2.1", "192.0.2.2"].map(|address| {
            let mut share = memory.share_for(ip(address));
            assert_eq!(share.resize(30), Ok(()));
            share
        });
        assert_eq!(memory.sources().len(), 2);
        assert_eq!(shares[0].resize(41), Err(MemoryFull::OfRelay));
        drop(shares);
        assert!(memory.sources().is_empty());
        assert_eq!(memory.used(), 0);
    }
}
