use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::net::IpAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::client_address::Source;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SourceKey {
    V4(u32),
    V6First64Bits(u64),
    #[cfg(unix)]
    UnixSocket,
}

impl From<Source> for SourceKey {
    fn from(source: Source) -> Self {
        match source {
            Source::Address(IpAddr::V4(address)) => Self::V4(address.to_bits()),
            Source::Address(IpAddr::V6(address)) => {
                Self::V6First64Bits((address.to_bits() >> 64) as u64)
            }
            #[cfg(unix)]
            Source::UnixSocket => Self::UnixSocket,
        }
    }
}

#[derive(Debug)]
pub struct Admission {
    max_total: usize,
    max_per_source: usize,
    total: AtomicUsize,
    per_source: Mutex<HashMap<SourceKey, usize>>,
}

impl Admission {
    pub fn new(max_total: usize, max_per_source: usize) -> Arc<Self> {
        Arc::new(Self {
            max_total,
            max_per_source,
            total: AtomicUsize::new(0),
            per_source: Mutex::new(HashMap::new()),
        })
    }

    pub fn enter(self: &Arc<Self>) -> Option<ConnectionPermit> {
        let before = self.total.fetch_add(1, Ordering::Relaxed);
        let permit = ConnectionPermit {
            admission: Arc::clone(self),
            source: None,
        };
        (before < self.max_total).then_some(permit)
    }

    fn sources(&self) -> MutexGuard<'_, HashMap<SourceKey, usize>> {
        self.per_source
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Debug)]
pub struct ConnectionPermit {
    admission: Arc<Admission>,
    source: Option<SourceKey>,
}

impl ConnectionPermit {
    pub fn count_against(&mut self, source: Source) -> bool {
        if self.admission.max_per_source == 0 || self.source.is_some() {
            return true;
        }
        let key = SourceKey::from(source);
        let mut sources = self.admission.sources();
        let count = sources.entry(key).or_insert(0);
        if *count >= self.admission.max_per_source {
            return false;
        }
        *count += 1;
        self.source = Some(key);
        true
    }
}

impl Drop for ConnectionPermit {
    fn drop(&mut self) {
        self.admission.total.fetch_sub(1, Ordering::Relaxed);
        if let Some(key) = self.source
            && let Entry::Occupied(mut entry) = self.admission.sources().entry(key)
        {
            *entry.get_mut() -= 1;
            if *entry.get() == 0 {
                entry.remove();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(text: &str) -> Source {
        text.parse::<IpAddr>().unwrap().into()
    }

    #[test]
    fn 全体の上限を超えると断り_減れば受ける() {
        let admission = Admission::new(2, 0);
        let first = admission.enter().unwrap();
        let _second = admission.enter().unwrap();
        assert!(admission.enter().is_none());
        drop(first);
        assert!(admission.enter().is_some());
    }

    #[test]
    fn 接続元ごとの上限を超えると断り_減れば受ける() {
        let admission = Admission::new(100, 2);
        let mut permits: Vec<_> = (0..3).map(|_| admission.enter().unwrap()).collect();
        let accepted: Vec<bool> = permits
            .iter_mut()
            .map(|permit| permit.count_against(ip("192.0.2.1")))
            .collect();
        assert_eq!(accepted, [true, true, false]);
        assert!(permits[2].count_against(ip("192.0.2.2")));
        permits.clear();
        assert!(admission.sources().is_empty());
        assert_eq!(admission.total.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn 同じ接続を二度数えない() {
        let admission = Admission::new(100, 1);
        let mut permit = admission.enter().unwrap();
        assert!(permit.count_against(ip("192.0.2.1")));
        assert!(permit.count_against(ip("192.0.2.1")));
        drop(permit);
        assert!(admission.sources().is_empty());
    }

    #[test]
    fn ipv6_は先頭の_64_ビットでまとめる() {
        let key = |text| SourceKey::from(ip(text));
        assert_eq!(key("2001:db8:1:2::1"), key("2001:db8:1:2:ffff::9"));
        assert_ne!(key("2001:db8:1:2::1"), key("2001:db8:1:3::1"));
    }

    #[test]
    fn ipv4_を写した_ipv6_は_ipv4_として数える() {
        let key = |text| SourceKey::from(ip(text));
        assert_eq!(key("::ffff:192.0.2.1"), key("192.0.2.1"));
        assert_ne!(key("::ffff:192.0.2.1"), key("::ffff:192.0.2.2"));
    }
}
