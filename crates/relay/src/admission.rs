use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::net::IpAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::client_address::Source;
use crate::config::Limits;
use crate::load::{Load, SourceLoad};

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
struct SourceUse {
    connections: usize,
    load: SourceLoad,
}

#[derive(Debug)]
pub struct Admission {
    max_total: usize,
    max_per_source: usize,
    max_load_per_source: Load,
    total: AtomicUsize,
    per_source: Mutex<HashMap<SourceKey, SourceUse>>,
}

impl Admission {
    pub fn new(limits: &Limits) -> Arc<Self> {
        Arc::new(Self {
            max_total: limits.max_connections,
            max_per_source: match limits.max_connections_per_ip {
                0 => usize::MAX,
                max => max,
            },
            max_load_per_source: limits.max_load_per_source(),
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

    fn sources(&self) -> MutexGuard<'_, HashMap<SourceKey, SourceUse>> {
        self.per_source
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Debug)]
pub struct ConnectionPermit {
    admission: Arc<Admission>,
    source: Option<(SourceKey, SourceLoad)>,
}

impl ConnectionPermit {
    pub fn count_against(&mut self, source: Source) -> bool {
        if self.source.is_some() {
            return true;
        }
        let key = SourceKey::from(source);
        let mut sources = self.admission.sources();
        let source = sources.entry(key).or_insert_with(|| SourceUse {
            connections: 0,
            load: SourceLoad::with_limit(self.admission.max_load_per_source),
        });
        if source.connections >= self.admission.max_per_source {
            return false;
        }
        source.connections += 1;
        self.source = Some((key, source.load.clone()));
        true
    }

    pub fn source_load(&self) -> SourceLoad {
        match &self.source {
            Some((_, load)) => load.clone(),
            None => SourceLoad::with_limit(self.admission.max_load_per_source),
        }
    }
}

impl Drop for ConnectionPermit {
    fn drop(&mut self) {
        self.admission.total.fetch_sub(1, Ordering::Relaxed);
        if let Some((key, _)) = self.source
            && let Entry::Occupied(mut entry) = self.admission.sources().entry(key)
        {
            entry.get_mut().connections -= 1;
            if entry.get().connections == 0 {
                entry.remove();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::load::ConnectionLoad;

    const MAX_VALUES: Load = Load {
        values: 10,
        bytes: 0,
    };
    const ONE_VALUE: Load = Load {
        values: 1,
        bytes: 0,
    };

    fn ip(text: &str) -> Source {
        text.parse::<IpAddr>().unwrap().into()
    }

    fn admission(max_connections: usize, max_connections_per_ip: usize) -> Arc<Admission> {
        Admission::new(&Limits {
            max_connections,
            max_connections_per_ip,
            max_filter_values_per_ip: MAX_VALUES.values,
            ..Limits::default()
        })
    }

    #[test]
    fn 同一接続元の接続は購読コストのクォータを共有し_全切断後にリセットする() {
        let admission = admission(100, 0);
        let load_from = |address: &str| {
            let mut permit = admission.enter().unwrap();
            assert!(permit.count_against(ip(address)));
            let load = ConnectionLoad::new(permit.source_load());
            (load, permit)
        };
        let (mut first, first_permit) = load_from("2001:db8:1:2::1");
        let (mut second, second_permit) = load_from("2001:db8:1:2::2");
        let (mut other, _other_permit) = load_from("2001:db8:1:3::1");
        assert!(first.try_add(MAX_VALUES).is_ok());
        assert!(second.try_add(ONE_VALUE).is_err());
        assert!(other.try_add(MAX_VALUES).is_ok());
        drop((first, first_permit));
        assert!(second.try_add(MAX_VALUES).is_ok());
        let (mut third, third_permit) = load_from("2001:db8:1:2::3");
        assert!(third.try_add(ONE_VALUE).is_err());
        drop((second, second_permit));
        assert!(third.try_add(MAX_VALUES).is_ok());
        drop((third, third_permit));
        assert_eq!(admission.sources().len(), 1);
    }

    #[test]
    fn 全体の上限を超えると拒否し_減少後に受理する() {
        let admission = admission(2, 0);
        let first = admission.enter().unwrap();
        let _second = admission.enter().unwrap();
        assert!(admission.enter().is_none());
        drop(first);
        assert!(admission.enter().is_some());
    }

    #[test]
    fn 接続元ごとの上限を超えると拒否し_減少後に受理する() {
        let admission = admission(100, 2);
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
        let admission = admission(100, 1);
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
    fn ipv4_射影_ipv6_は_ipv4_として集計する() {
        let key = |text| SourceKey::from(ip(text));
        assert_eq!(key("::ffff:192.0.2.1"), key("192.0.2.1"));
        assert_ne!(key("::ffff:192.0.2.1"), key("::ffff:192.0.2.2"));
    }
}
