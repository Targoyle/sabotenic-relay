use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::net::IpAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::time::Instant;

use crate::client_address::Source;
use crate::config::Limits;
use crate::load::{Load, SourceLoad};
use crate::quota::{Quota, Usage, UsageLimits};

const MAX_REMEMBERED_SOURCES: usize = 65_536;
const FIRST_SWEEP_AT: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SourceKey {
    V4(u32),
    V6First64Bits(u64),
    V6First48Bits(u64),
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

impl SourceKey {
    pub fn of_network(source: Source) -> Option<Self> {
        Self::from(source).network()
    }

    pub fn network(self) -> Option<Self> {
        match self {
            Self::V6First64Bits(bits) => Some(Self::V6First48Bits(bits >> 16)),
            _ => None,
        }
    }
}

#[derive(Debug)]
struct SourceUse {
    connections: usize,
    load: SourceLoad,
    usage: Arc<Usage>,
}

impl SourceUse {
    fn new(max_load: Load, usage: &Arc<UsageLimits>, now: Instant) -> Self {
        Self {
            connections: 0,
            load: SourceLoad::with_limit(max_load),
            usage: Arc::new(Usage::new(Arc::clone(usage), now)),
        }
    }

    fn is_in_use(&self) -> bool {
        self.connections > 0 || self.usage.has_queued_events()
    }
}

#[derive(Debug)]
struct Sources {
    uses: HashMap<SourceKey, SourceUse>,
    sweep_at: usize,
    max_idle: usize,
}

impl Sources {
    fn connections_of(&self, key: SourceKey) -> usize {
        self.uses.get(&key).map_or(0, |of_key| of_key.connections)
    }

    fn enter(&mut self, key: SourceKey, new: impl FnOnce() -> SourceUse) -> &SourceUse {
        let of_key = self.uses.entry(key).or_insert_with(new);
        of_key.connections += 1;
        of_key
    }

    fn leave(&mut self, key: SourceKey, now: Instant) {
        let Entry::Occupied(mut entry) = self.uses.entry(key) else {
            return;
        };
        let of_key = entry.get_mut();
        of_key.connections = of_key.connections.saturating_sub(1);
        if !of_key.is_in_use() && of_key.usage.secs_until_forgettable(now) <= 0.0 {
            entry.remove();
        }
    }

    fn forget_idle_ones_when_crowded(&mut self, now: Instant) {
        if self.uses.len() < self.sweep_at {
            return;
        }
        let mut idle = Vec::new();
        self.uses.retain(|key, of_key| {
            if of_key.is_in_use() {
                return true;
            }
            let secs = of_key.usage.secs_until_forgettable(now);
            if secs > 0.0 {
                idle.push((secs, *key));
            }
            secs > 0.0
        });
        let kept = self.max_idle / 2;
        if idle.len() > kept {
            let forgotten = idle.len() - kept;
            idle.select_nth_unstable_by(forgotten - 1, |(a, _), (b, _)| a.total_cmp(b));
            for (_, key) in idle.iter().take(forgotten) {
                self.uses.remove(key);
            }
        }
        let growth = self.uses.len().clamp(FIRST_SWEEP_AT.min(kept), kept);
        self.sweep_at = self.uses.len() + growth;
    }
}

#[derive(Debug)]
pub struct Admission {
    max_total: usize,
    max_per_source: usize,
    max_per_network: Option<usize>,
    max_load_per_source: Load,
    max_load_per_network: Load,
    usage_per_source: Arc<UsageLimits>,
    usage_per_network: Arc<UsageLimits>,
    total: AtomicUsize,
    sources: Mutex<Sources>,
}

impl Admission {
    pub fn new(limits: &Limits, write_queue_bytes: usize) -> Arc<Self> {
        Self::remembering(MAX_REMEMBERED_SOURCES, limits, write_queue_bytes)
    }

    fn remembering(
        max_idle_sources: usize,
        limits: &Limits,
        write_queue_bytes: usize,
    ) -> Arc<Self> {
        let max_per_source = match limits.max_connections_per_ip {
            0 => usize::MAX,
            max => max,
        };
        let max_per_network = limits.sums_up_ipv6_networks().then(|| {
            let multiple = usize::try_from(limits.ipv6_48_limit_multiple).unwrap_or(usize::MAX);
            max_per_source.saturating_mul(multiple)
        });
        Arc::new(Self {
            max_total: limits.max_connections,
            max_per_source,
            max_per_network,
            max_load_per_source: limits.max_load_per_source(),
            max_load_per_network: limits.max_load_per_network(),
            usage_per_source: Arc::new(UsageLimits::per_source(limits, write_queue_bytes)),
            usage_per_network: Arc::new(UsageLimits::per_network(limits, write_queue_bytes)),
            total: AtomicUsize::new(0),
            sources: Mutex::new(Sources {
                uses: HashMap::new(),
                sweep_at: FIRST_SWEEP_AT.min(max_idle_sources),
                max_idle: max_idle_sources,
            }),
        })
    }

    pub fn enter(self: &Arc<Self>) -> Option<ConnectionPermit> {
        let before = self.total.fetch_add(1, Ordering::Relaxed);
        let permit = ConnectionPermit {
            admission: Arc::clone(self),
            counted: None,
        };
        (before < self.max_total).then_some(permit)
    }

    fn new_source(&self, now: Instant) -> SourceUse {
        SourceUse::new(self.max_load_per_source, &self.usage_per_source, now)
    }

    fn new_network(&self, now: Instant) -> SourceUse {
        SourceUse::new(self.max_load_per_network, &self.usage_per_network, now)
    }

    fn sources(&self) -> MutexGuard<'_, Sources> {
        self.sources.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Debug)]
struct Counted {
    source: SourceKey,
    network: Option<SourceKey>,
    load: SourceLoad,
    quota: Quota,
}

#[derive(Debug)]
pub struct ConnectionPermit {
    admission: Arc<Admission>,
    counted: Option<Counted>,
}

impl ConnectionPermit {
    pub fn count_against(&mut self, source: Source) -> bool {
        if self.counted.is_some() {
            return true;
        }
        let now = Instant::now();
        let admission = &self.admission;
        let key = SourceKey::from(source);
        let network = admission
            .max_per_network
            .and_then(|max| Some((SourceKey::of_network(source)?, max)));
        let mut sources = admission.sources();
        let is_full = sources.connections_of(key) >= admission.max_per_source
            || network.is_some_and(|(network, max)| sources.connections_of(network) >= max);
        if is_full {
            return false;
        }
        sources.forget_idle_ones_when_crowded(now);
        let network = network.map(|(network, _)| network);
        let of_network = network.map(|network| {
            let of_network = sources.enter(network, || admission.new_network(now));
            (of_network.load.clone(), Arc::clone(&of_network.usage))
        });
        let (load_of_network, usage_of_network) = of_network.unzip();
        let of_source = sources.enter(key, || admission.new_source(now));
        self.counted = Some(Counted {
            source: key,
            network,
            load: of_source.load.clone().within(load_of_network.as_ref()),
            quota: Quota::new(Arc::clone(&of_source.usage), usage_of_network),
        });
        true
    }

    pub fn source_load(&self) -> SourceLoad {
        match &self.counted {
            Some(counted) => counted.load.clone(),
            None => SourceLoad::with_limit(self.admission.max_load_per_source),
        }
    }

    pub fn quota(&self) -> Quota {
        match &self.counted {
            Some(counted) => counted.quota.clone(),
            None => Quota::new(self.admission.new_source(Instant::now()).usage, None),
        }
    }
}

impl Drop for ConnectionPermit {
    fn drop(&mut self) {
        self.admission.total.fetch_sub(1, Ordering::Relaxed);
        let Some(counted) = &self.counted else {
            return;
        };
        let now = Instant::now();
        let mut sources = self.admission.sources();
        for key in [Some(counted.source), counted.network]
            .into_iter()
            .flatten()
        {
            sources.leave(key, now);
        }
    }
}

#[cfg(test)]
mod tests {
    use sabotenic_proto::Filter;
    use sabotenic_proto::signing::SigningKey;
    use sabotenic_subs::estimate_memory;

    use super::*;
    use crate::flow::{EventBody, EventBudget, LiveEvent};
    use crate::load::{ConnectionLoad, OverLimit};
    use crate::memory::MemoryTotal;

    const WRITE_QUEUE: usize = 16 * 1024 * 1024;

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
        Admission::new(
            &Limits {
                max_connections,
                max_connections_per_ip,
                max_filter_values_per_ip: MAX_VALUES.values,
                ..Limits::default()
            },
            WRITE_QUEUE,
        )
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
        assert_eq!(admission.sources().uses.len(), 2);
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
        assert!(admission.sources().uses.is_empty());
        assert_eq!(admission.total.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn 同じ接続を二度数えない() {
        let admission = admission(100, 1);
        let mut permit = admission.enter().unwrap();
        assert!(permit.count_against(ip("192.0.2.1")));
        assert!(permit.count_against(ip("192.0.2.1")));
        drop(permit);
        assert!(admission.sources().uses.is_empty());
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

    fn permit_from(admission: &Arc<Admission>, address: &str) -> Option<ConnectionPermit> {
        let mut permit = admission.enter().unwrap();
        permit.count_against(ip(address)).then_some(permit)
    }

    #[test]
    fn 接続し直しても_使った分が回復するまでは上限を引き継ぐ() {
        let admission = Admission::new(
            &Limits {
                max_connections_per_ip: 1,
                event_rate_per_sec: 1,
                event_burst: 2,
                ..Limits::default()
            },
            WRITE_QUEUE,
        );
        let now = Instant::now();
        let later = now + std::time::Duration::from_secs(1000);
        for address in ["192.0.2.1", "2001:db8:1:2::1"] {
            let mut accepted = 0;
            for _ in 0..10 {
                let permit = permit_from(&admission, address).unwrap();
                let quota = permit.quota();
                accepted += (0..2).filter(|_| quota.take_event(now).is_ok()).count();
            }
            assert_eq!(accepted, 2, "{address}");
        }
        assert_eq!(admission.sources().uses.len(), 3);
        let quota = permit_from(&admission, "192.0.2.1").unwrap().quota();
        assert_eq!(quota.take_event(later), Ok(()));
        let other = permit_from(&admission, "192.0.2.2").unwrap().quota();
        assert_eq!(other.take_event(now), Ok(()));
    }

    #[test]
    fn ipv6_は先頭_48_ビットの合計にも_倍数で決めた上限がある() {
        let admission = |ipv6_48_limit_multiple| {
            Admission::new(
                &Limits {
                    max_connections_per_ip: 2,
                    ipv6_48_limit_multiple,
                    ..Limits::default()
                },
                WRITE_QUEUE,
            )
        };
        let accepted = |admission: &Arc<Admission>, network: &str| -> Vec<ConnectionPermit> {
            (0..20)
                .filter_map(|subnet| permit_from(admission, &format!("{network}:{subnet:x}::1")))
                .collect()
        };
        let limited = admission(3);
        let mut permits = accepted(&limited, "2001:db8:1");
        assert_eq!(permits.len(), 6);
        assert_eq!(accepted(&limited, "2001:db8:2").len(), 6);
        assert!(permit_from(&limited, "192.0.2.1").is_some());
        permits.pop();
        assert!(permit_from(&limited, "2001:db8:1:ff::1").is_some());
        drop(permits);
        assert!(limited.sources().uses.is_empty());
        assert_eq!(accepted(&admission(0), "2001:db8:1").len(), 20);
    }

    fn load_from(
        admission: &Arc<Admission>,
        address: &str,
    ) -> Option<(ConnectionLoad, ConnectionPermit)> {
        let permit = permit_from(admission, address)?;
        Some((ConnectionLoad::new(permit.source_load()), permit))
    }

    #[test]
    fn 購読のメモリは_ipv6_の先頭_48_ビットの合計で_接続元_1_つの_2_倍まで() {
        let of_one_source = Load::of_bytes(Limits::default().max_load_per_source().bytes);
        let fill = |ipv6_48_limit_multiple, addresses: [&str; 3]| {
            let limits = Limits {
                ipv6_48_limit_multiple,
                ..Limits::default()
            };
            let admission = Admission::new(&limits, WRITE_QUEUE);
            let mut open = addresses.map(|address| load_from(&admission, address).unwrap());
            let accepted = open
                .each_mut()
                .map(|(load, _)| load.try_add(of_one_source).is_ok());
            (accepted, open)
        };
        let same_network = ["2001:db8:1:1::1", "2001:db8:1:2::1", "2001:db8:1:3::1"];
        let (accepted, open) = fill(8, same_network);
        assert_eq!(accepted, [true, true, false]);
        let [first, _second, (mut third, _permit)] = open;
        assert_eq!(
            third.try_add(Load::of_bytes(1)),
            Err(OverLimit::BytesOfNetwork)
        );
        drop(first);
        assert_eq!(third.try_add(of_one_source), Ok(()));
        for (multiple, addresses) in [
            (0, same_network),
            (8, ["2001:db8:1:1::1", "2001:db8:1:2::1", "2001:db8:2:1::1"]),
            (8, ["192.0.2.1", "192.0.2.2", "192.0.2.3"]),
        ] {
            assert_eq!(fill(multiple, addresses).0, [true; 3], "{addresses:?}");
        }
    }

    #[test]
    fn 既定の設定で_同じ_48_ビットからの接続は_数の上限まで_フォロー_1000_人のタイムラインを開ける()
    {
        const FOLLOWS: usize = 1000;
        let admission = Admission::new(&Limits::default(), WRITE_QUEUE);
        let follows = Filter {
            authors: Some((0..FOLLOWS).map(|n| [(n % 251) as u8; 32]).collect()),
            ..Filter::default()
        };
        let timeline = Load {
            values: FOLLOWS,
            bytes: estimate_memory(&[follows]),
        };
        let mut open: Vec<_> = (0..1000)
            .map_while(|home| load_from(&admission, &format!("2001:db8:1:{home:x}::1")))
            .collect();
        assert_eq!(open.len(), 256);
        for (load, _) in &mut open {
            assert_eq!(load.try_add(timeline), Ok(()));
        }
    }

    #[test]
    fn 切断後に残す状態の数には上限があり_使用量の多い接続元を優先して残す() {
        const MAX_IDLE: usize = 100;
        let admission = Admission::remembering(
            MAX_IDLE,
            &Limits {
                max_connections_per_ip: 1,
                event_rate_per_sec: 1,
                event_burst: 50,
                ..Limits::default()
            },
            WRITE_QUEUE,
        );
        let now = Instant::now();
        let use_up = |address: &str, events: usize| {
            let permit = permit_from(&admission, address).unwrap();
            let quota = permit.quota();
            (0..events)
                .filter(|_| quota.take_event(now).is_ok())
                .count()
        };
        let staying = permit_from(&admission, "198.51.100.1").unwrap();
        assert_eq!(use_up("192.0.2.1", 60), 50);
        for n in 0..5000 {
            use_up(&format!("10.0.{}.{}", n / 256, n % 256), 20);
            assert!(admission.sources().uses.len() <= MAX_IDLE + 2, "{n}");
        }
        let recovered = use_up("192.0.2.1", 60);
        assert!(recovered < 25, "{recovered}");
        let of_staying = SourceKey::from(ip("198.51.100.1"));
        assert_eq!(admission.sources().connections_of(of_staying), 1);
        drop(staying);
    }

    #[test]
    fn 接続し直しても_書き込みを待つイベントの分は接続元の枠を占有する() {
        let event = SigningKey::from_seed(1).sign_event(1, 20_000, vec![], "x".repeat(1000));
        let live = LiveEvent {
            event,
            body: EventBody::from_json(Vec::new(), &MemoryTotal::default()),
        };
        let write_queue = live.memory_estimate() * 8;
        let limits = Limits {
            max_connections_per_ip: 1,
            write_cost_per_sec_per_ip: 0,
            write_cost_burst_per_ip: 0,
            max_stored_mib_per_day_per_ip: 0,
            ..Limits::default()
        };
        let admission = Admission::new(&limits, write_queue);
        let total = EventBudget::new(write_queue);
        for address in ["192.0.2.1", "2001:db8:1:2::1"] {
            let reserve = || {
                let permit = permit_from(&admission, address).unwrap();
                permit.quota().try_reserve(&total, &live)
            };
            let queued = reserve().unwrap();
            assert!(reserve().is_err(), "{address}");
            admission.sources().sweep_at = 0;
            assert!(reserve().is_err(), "{address}");
            drop(queued);
            assert!(reserve().is_ok(), "{address}");
        }
        assert!(total.is_unused());
        permit_from(&admission, "192.0.2.1").unwrap();
        permit_from(&admission, "2001:db8:1:2::1").unwrap();
        assert!(admission.sources().uses.is_empty());
    }
}
