use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use sabotenic_proto::Event;
use sabotenic_store::{stored_bytes, writing_cost};
use tokio::time::Instant;

use crate::config::Limits;
use crate::flow::{EventBudget, EventReservation, LiveEvent};
use crate::free_space::ScarceSpace;
use crate::groups::AddedCost;
use crate::metrics::WriteQueueShare;
use crate::rate::WaitMillis;

const MIB: f64 = 1024.0 * 1024.0;
const SECS_PER_DAY: f64 = 24.0 * 60.0 * 60.0;
const ROUNDING_ERROR: f64 = 1e-6;
const KIND_DELETION_REQUEST: u16 = 5;
const SHORT_EVENT_BYTES: usize = 8 * 1024;
const UNITS_TO_FIND_EVENTS_TO_ERASE: usize = 1000;
const KINDS_ACCEPTED_LIKE_SHORT_EVENTS: [u16; 5] = [0, 3, KIND_DELETION_REQUEST, 62, 10002];
const SOURCES_SHARING_WRITE_QUEUE: usize = 8;
const NETWORKS_SHARING_WRITE_QUEUE: usize = 4;
const SHARE_OF_SCARCE_SPACE: SpaceShare = SpaceShare {
    essential: 1.0 / 8.0,
    bulky: 1.0 / 64.0,
};
const SHARE_OF_SCARCE_SPACE_PER_NETWORK: SpaceShare = SpaceShare {
    essential: 1.0 / 4.0,
    bulky: 1.0 / 32.0,
};

#[derive(Debug, Clone, Copy, PartialEq)]
struct Allowance {
    capacity: f64,
    per_sec: f64,
}

impl Allowance {
    fn new(per_sec: u32, capacity: u32) -> Option<Self> {
        (per_sec != 0).then(|| Self {
            capacity: f64::from(capacity),
            per_sec: f64::from(per_sec),
        })
    }

    fn per_day(amount: f64) -> Self {
        Self {
            capacity: amount,
            per_sec: amount / SECS_PER_DAY,
        }
    }

    fn times(self, multiple: f64) -> Self {
        Self {
            capacity: self.capacity * multiple,
            per_sec: self.per_sec * multiple,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct SpaceShare {
    essential: f64,
    bulky: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UsageLimits {
    events: Option<Allowance>,
    requests: Option<Allowance>,
    writes: Option<Allowance>,
    stored: Option<Allowance>,
    share_of_scarce_space: SpaceShare,
    queued_event_bytes: usize,
}

impl UsageLimits {
    pub fn per_source(limits: &Limits, write_queue_bytes: usize) -> Self {
        let connections = u32::try_from(limits.max_connections_per_ip).unwrap_or(u32::MAX);
        let of_all_connections = |per_sec, burst| {
            Allowance::new(per_sec, burst)
                .filter(|_| connections != 0)
                .map(|one| one.times(f64::from(connections)))
        };
        let stored_mib = limits.max_stored_mib_per_day_per_ip;
        Self {
            events: of_all_connections(limits.event_rate_per_sec, limits.event_burst),
            requests: of_all_connections(limits.req_rate_per_sec, limits.req_burst),
            writes: Allowance::new(
                limits.write_cost_per_sec_per_ip,
                limits.write_cost_burst_per_ip,
            ),
            stored: (stored_mib != 0).then(|| Allowance::per_day(f64::from(stored_mib) * MIB)),
            share_of_scarce_space: SHARE_OF_SCARCE_SPACE,
            queued_event_bytes: write_queue_bytes / SOURCES_SHARING_WRITE_QUEUE,
        }
    }

    pub fn per_network(limits: &Limits, write_queue_bytes: usize) -> Self {
        let multiple = f64::from(limits.ipv6_48_limit_multiple);
        let source = Self::per_source(limits, write_queue_bytes);
        let times = |one: Option<Allowance>| one.map(|one| one.times(multiple));
        Self {
            events: times(source.events),
            requests: times(source.requests),
            writes: times(source.writes),
            stored: times(source.stored),
            share_of_scarce_space: SHARE_OF_SCARCE_SPACE_PER_NETWORK,
            queued_event_bytes: write_queue_bytes / NETWORKS_SHARING_WRITE_QUEUE,
        }
    }

    fn deletion_requests(&self, space: ScarceSpace) -> Allowance {
        let left = space.left_for_deletion_requests as f64;
        Allowance::per_day(left * self.share_of_scarce_space.essential)
    }

    fn stored(&self, scarce_space: Option<ScarceSpace>) -> Option<Allowance> {
        let Some(space) = scarce_space else {
            return self.stored;
        };
        let share = space.left as f64 * self.share_of_scarce_space.essential;
        let capacity = self
            .stored
            .map_or(share, |stored| stored.capacity.min(share));
        Some(Allowance::per_day(capacity))
    }
}

#[derive(Debug)]
struct Meter {
    used: f64,
    drained_at: Instant,
}

impl Meter {
    fn new(now: Instant) -> Self {
        Self {
            used: 0.0,
            drained_at: now,
        }
    }

    fn drain(&mut self, allowance: Option<Allowance>, now: Instant) {
        let elapsed = now.saturating_duration_since(self.drained_at);
        self.drained_at += elapsed;
        self.used = match allowance {
            Some(allowance) => (self.used - elapsed.as_secs_f64() * allowance.per_sec).max(0.0),
            None => 0.0,
        };
    }

    fn check(&self, amount: f64, allowance: Option<Allowance>) -> Result<(), WaitMillis> {
        let Some(Allowance { capacity, per_sec }) = allowance else {
            return Ok(());
        };
        let excess = self.used + amount.min(capacity) - capacity;
        if excess <= ROUNDING_ERROR {
            return Ok(());
        }
        Err(WaitMillis((excess / per_sec * 1000.0).ceil() as u64))
    }

    fn give_back(&mut self, amount: f64) {
        self.used = (self.used - amount).max(0.0);
    }

    fn time_to_drain(&mut self, allowance: Option<Allowance>, now: Instant) -> f64 {
        self.drain(allowance, now);
        allowance.map_or(0.0, |allowance| self.used / allowance.per_sec)
    }
}

#[derive(Debug)]
struct Meters {
    events: Meter,
    requests: Meter,
    writes: Meter,
    stored: Meter,
    last_stored_allowance: Option<Allowance>,
    deletion_requests: Meter,
    last_deletion_allowance: Option<Allowance>,
}

#[derive(Debug)]
pub struct Usage {
    limits: Arc<UsageLimits>,
    meters: Mutex<Meters>,
    queued_events: EventBudget,
}

impl Usage {
    pub fn new(limits: Arc<UsageLimits>, now: Instant) -> Self {
        let last_stored_allowance = limits.stored;
        let queued_events = EventBudget::new(limits.queued_event_bytes.max(1));
        Self {
            queued_events,
            limits,
            meters: Mutex::new(Meters {
                events: Meter::new(now),
                requests: Meter::new(now),
                writes: Meter::new(now),
                stored: Meter::new(now),
                last_stored_allowance,
                deletion_requests: Meter::new(now),
                last_deletion_allowance: None,
            }),
        }
    }

    pub fn has_queued_events(&self) -> bool {
        !self.queued_events.is_unused()
    }

    pub fn secs_until_forgettable(&self, now: Instant) -> f64 {
        let limits = &self.limits;
        let mut meters = self.lock();
        let stored = meters.last_stored_allowance;
        let deletions = meters.last_deletion_allowance;
        [
            meters.events.time_to_drain(limits.events, now),
            meters.requests.time_to_drain(limits.requests, now),
            meters.writes.time_to_drain(limits.writes, now),
            meters.stored.time_to_drain(stored, now),
            meters.deletion_requests.time_to_drain(deletions, now),
        ]
        .into_iter()
        .fold(0.0, f64::max)
    }

    fn lock(&self) -> MutexGuard<'_, Meters> {
        self.meters.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StorageCost {
    pub units: usize,
    bytes: usize,
    is_essential: bool,
    requests_deletion: bool,
}

impl StorageCost {
    pub fn of(event: &Event, json: &[u8]) -> Self {
        let bytes = stored_bytes(event, json);
        Self {
            units: writing_cost(event, json),
            bytes,
            is_essential: bytes <= SHORT_EVENT_BYTES
                || KINDS_ACCEPTED_LIKE_SHORT_EVENTS.contains(&event.kind),
            requests_deletion: event.kind == KIND_DELETION_REQUEST,
        }
    }

    pub fn of_vanish_request(request: &Event, json: &[u8]) -> Self {
        let cost = Self::of(request, json);
        Self {
            units: cost.units.saturating_add(UNITS_TO_FIND_EVENTS_TO_ERASE),
            requests_deletion: true,
            ..cost
        }
    }

    pub fn with(self, added: AddedCost) -> Self {
        Self {
            units: self.units.saturating_add(added.units),
            bytes: self.bytes.saturating_add(added.bytes),
            ..self
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum StorageRefusal {
    #[error("rate-limited: too much data written from your address in a short time")]
    WriteCost(WaitMillis),
    #[error("rate-limited: too much data stored from your address in the last day")]
    DailyAmount(WaitMillis),
    #[error("rate-limited: the relay is low on storage space and accepts only short events")]
    LargeWhileScarce,
    #[error(
        "rate-limited: the relay is low on storage space and has stored too much from your address"
    )]
    ShareWhileScarce,
}

impl StorageRefusal {
    pub fn wait(self) -> Option<WaitMillis> {
        match self {
            Self::WriteCost(wait) | Self::DailyAmount(wait) => Some(wait),
            Self::LargeWhileScarce | Self::ShareWhileScarce => None,
        }
    }
}

fn check_storage(
    limits: &UsageLimits,
    meters: &mut Meters,
    cost: StorageCost,
    scarce_space: Option<ScarceSpace>,
    now: Instant,
) -> Result<(), StorageRefusal> {
    match scarce_space {
        Some(space) if cost.requests_deletion => {
            check_deletion_request(limits, meters, cost, space, now)?;
        }
        _ => check_stored(limits, meters, cost, scarce_space, now)?,
    }
    meters.writes.drain(limits.writes, now);
    meters
        .writes
        .check(cost.units as f64, limits.writes)
        .map_err(StorageRefusal::WriteCost)
}

fn check_deletion_request(
    limits: &UsageLimits,
    meters: &mut Meters,
    cost: StorageCost,
    space: ScarceSpace,
    now: Instant,
) -> Result<(), StorageRefusal> {
    let allowance = limits.deletion_requests(space);
    meters.last_deletion_allowance = Some(allowance);
    meters.deletion_requests.drain(Some(allowance), now);
    if meters.deletion_requests.used + cost.bytes as f64 > allowance.capacity {
        return Err(StorageRefusal::ShareWhileScarce);
    }
    Ok(())
}

fn check_stored(
    limits: &UsageLimits,
    meters: &mut Meters,
    cost: StorageCost,
    scarce_space: Option<ScarceSpace>,
    now: Instant,
) -> Result<(), StorageRefusal> {
    meters.last_stored_allowance = limits.stored(scarce_space);
    meters.stored.drain(meters.last_stored_allowance, now);
    if let Some(space) = scarce_space {
        let used = meters.stored.used + cost.bytes as f64;
        let fits_in = |share: f64| used <= space.left as f64 * share;
        let share = limits.share_of_scarce_space;
        if !fits_in(share.essential) {
            return Err(StorageRefusal::ShareWhileScarce);
        }
        if !cost.is_essential && !fits_in(share.bulky) {
            return Err(StorageRefusal::LargeWhileScarce);
        }
    }
    meters
        .stored
        .check(cost.bytes as f64, limits.stored)
        .map_err(StorageRefusal::DailyAmount)
}

#[derive(Debug, Clone)]
pub struct Quota {
    source: Arc<Usage>,
    network: Option<Arc<Usage>>,
}

struct Locked<'q> {
    limits: &'q UsageLimits,
    meters: MutexGuard<'q, Meters>,
}

impl Quota {
    pub fn new(source: Arc<Usage>, network: Option<Arc<Usage>>) -> Self {
        Self { source, network }
    }

    fn lock(&self) -> [Option<Locked<'_>>; 2] {
        [Some(&self.source), self.network.as_ref()].map(|usage| {
            usage.map(|usage| Locked {
                limits: &usage.limits,
                meters: usage.lock(),
            })
        })
    }

    pub fn try_reserve(
        &self,
        total: &EventBudget,
        event: &LiveEvent,
    ) -> Result<EventReservation, WriteQueueShare> {
        let bytes = event.memory_estimate();
        let reserve = |budget: &EventBudget, share| budget.try_reserve(bytes).ok_or(share);
        let of_source = reserve(&self.source.queued_events, WriteQueueShare::Source)?;
        let of_network = match &self.network {
            Some(network) => Some(reserve(&network.queued_events, WriteQueueShare::Network)?),
            None => None,
        };
        let in_total = reserve(total, WriteQueueShare::Relay)?;
        Ok(EventReservation::of_client(in_total, of_source, of_network))
    }

    pub async fn reserve(
        &self,
        total: &EventBudget,
        event: &LiveEvent,
    ) -> Option<EventReservation> {
        let bytes = event.memory_estimate();
        let of_source = self.source.queued_events.reserve(bytes).await?;
        let of_network = match &self.network {
            Some(network) => Some(network.queued_events.reserve(bytes).await?),
            None => None,
        };
        let in_total = total.reserve(bytes).await?;
        Some(EventReservation::of_client(in_total, of_source, of_network))
    }

    pub fn take_event(&self, now: Instant) -> Result<(), WaitMillis> {
        self.take_one(now, |limits| limits.events, |meters| &mut meters.events)
    }

    pub fn take_request(&self, now: Instant) -> Result<(), WaitMillis> {
        self.take_one(now, |limits| limits.requests, |meters| &mut meters.requests)
    }

    fn take_one(
        &self,
        now: Instant,
        allowance: impl Fn(&UsageLimits) -> Option<Allowance>,
        meter: impl Fn(&mut Meters) -> &mut Meter,
    ) -> Result<(), WaitMillis> {
        let mut scopes = self.lock();
        for Locked { limits, meters } in scopes.iter_mut().flatten() {
            let meter = meter(meters);
            meter.drain(allowance(limits), now);
            meter.check(1.0, allowance(limits))?;
        }
        for Locked { meters, .. } in scopes.iter_mut().flatten() {
            meter(meters).used += 1.0;
        }
        Ok(())
    }

    pub fn charge(
        &self,
        cost: StorageCost,
        scarce_space: Option<ScarceSpace>,
        now: Instant,
    ) -> Result<StorageCharge, StorageRefusal> {
        let mut scopes = self.lock();
        for Locked { limits, meters } in scopes.iter_mut().flatten() {
            check_storage(limits, meters, cost, scarce_space, now)?;
        }
        let stored_in: fn(&mut Meters) -> &mut Meter =
            match scarce_space.is_some() && cost.requests_deletion {
                true => |meters| &mut meters.deletion_requests,
                false => |meters| &mut meters.stored,
            };
        for Locked { meters, .. } in scopes.iter_mut().flatten() {
            meters.writes.used += cost.units as f64;
            stored_in(meters).used += cost.bytes as f64;
        }
        Ok(StorageCharge {
            quota: self.clone(),
            cost,
            stored_in,
            is_kept: false,
        })
    }
}

#[derive(Debug)]
#[must_use = "gives the charged amount back when dropped"]
pub struct StorageCharge {
    quota: Quota,
    cost: StorageCost,
    stored_in: fn(&mut Meters) -> &mut Meter,
    is_kept: bool,
}

impl StorageCharge {
    pub fn units(&self) -> usize {
        self.cost.units
    }

    pub fn keep(mut self) {
        self.is_kept = true;
    }
}

impl Drop for StorageCharge {
    fn drop(&mut self) {
        if self.is_kept {
            return;
        }
        for Locked { meters, .. } in self.quota.lock().iter_mut().flatten() {
            meters.writes.give_back(self.cost.units as f64);
            (self.stored_in)(meters).give_back(self.cost.bytes as f64);
        }
    }
}

#[cfg(test)]
impl Quota {
    pub fn unlimited() -> Self {
        let limits = Limits {
            event_rate_per_sec: 0,
            req_rate_per_sec: 0,
            write_cost_per_sec_per_ip: 0,
            max_stored_mib_per_day_per_ip: 0,
            ..Limits::default()
        };
        let limits = Arc::new(UsageLimits::per_source(&limits, usize::MAX));
        Self::new(Arc::new(Usage::new(limits, Instant::now())), None)
    }
}

#[cfg(test)]
mod tests {
    use std::pin::{Pin, pin};
    use std::task::{Context, Poll, Waker};
    use std::time::Duration;

    use sabotenic_proto::signing::SigningKey;

    use super::*;
    use crate::flow::EventBody;
    use crate::memory::MemoryTotal;

    const KIB: usize = 1024;
    const WRITE_QUEUE: usize = 16 * 1024 * KIB;
    const MANY_BYTES: usize = 1024 * KIB;
    const HOUR: Duration = Duration::from_secs(60 * 60);
    const DAY: Duration = Duration::from_secs(24 * 60 * 60);

    fn limits() -> Limits {
        Limits {
            max_connections_per_ip: 2,
            event_rate_per_sec: 1,
            event_burst: 4,
            req_rate_per_sec: 8,
            req_burst: 16,
            write_cost_per_sec_per_ip: 10,
            write_cost_burst_per_ip: 100,
            max_stored_mib_per_day_per_ip: 24,
            ipv6_48_limit_multiple: 3,
            ..Limits::default()
        }
    }

    fn usage(limits: UsageLimits, now: Instant) -> Arc<Usage> {
        Arc::new(Usage::new(Arc::new(limits), now))
    }

    fn quota(limits: &Limits, now: Instant) -> Quota {
        Quota::new(
            usage(UsageLimits::per_source(limits, WRITE_QUEUE), now),
            None,
        )
    }

    fn cost(units: usize, bytes: usize) -> StorageCost {
        StorageCost {
            units,
            bytes,
            is_essential: true,
            requests_deletion: false,
        }
    }

    fn deletion(bytes: usize) -> StorageCost {
        StorageCost {
            requests_deletion: true,
            ..cost(0, bytes)
        }
    }

    fn scarce(left: usize) -> Option<ScarceSpace> {
        Some(ScarceSpace {
            left: left as u64,
            left_for_deletion_requests: left as u64 + 16 * MANY_BYTES as u64,
        })
    }

    fn bulky(bytes: usize) -> StorageCost {
        StorageCost {
            is_essential: false,
            ..cost(0, bytes)
        }
    }

    fn keep(charged: Result<StorageCharge, StorageRefusal>) -> Result<(), StorageRefusal> {
        charged.map(StorageCharge::keep)
    }

    fn accepted(mut take: impl FnMut() -> bool) -> usize {
        (0..100_000).take_while(|_| take()).count()
    }

    #[test]
    fn 頻度は_接続_1_本の上限と接続数の上限の積に収まる() {
        let start = Instant::now();
        let quota = quota(&limits(), start);
        let events = |now| accepted(|| quota.take_event(now).is_ok());
        let requests = |now| accepted(|| quota.take_request(now).is_ok());
        assert_eq!((events(start), requests(start)), (8, 32));
        let Err(WaitMillis(wait)) = quota.take_event(start) else {
            panic!("拒否するはず");
        };
        assert_eq!(wait, 500);
        let later = start + Duration::from_millis(wait);
        assert_eq!((events(later), requests(later)), (1, 8));
        assert_eq!((events(start + DAY), requests(start + DAY)), (8, 32));
    }

    #[test]
    fn 接続ごとの頻度か接続数が無制限なら_接続元ごとの頻度も制限しない() {
        let start = Instant::now();
        for unlimited in [
            Limits {
                max_connections_per_ip: 0,
                ..limits()
            },
            Limits {
                event_rate_per_sec: 0,
                event_burst: 0,
                ..limits()
            },
        ] {
            let quota = quota(&unlimited, start);
            assert_eq!(accepted(|| quota.take_event(start).is_ok()), 100_000);
        }
    }

    #[test]
    fn 短時間の書き込みは_コストの合計で制限し_時間とともに回復する() {
        let start = Instant::now();
        let quota = quota(&limits(), start);
        keep(quota.charge(cost(70, 1), None, start)).unwrap();
        keep(quota.charge(cost(30, 1), None, start)).unwrap();
        let refused = keep(quota.charge(cost(20, 1), None, start)).unwrap_err();
        assert_eq!(refused, StorageRefusal::WriteCost(WaitMillis(2000)));
        let later = start + Duration::from_secs(2);
        keep(quota.charge(cost(20, 1), None, later)).unwrap();
        assert!(quota.charge(cost(1, 1), None, later).is_err());
    }

    #[test]
    fn 上限より大きい_1_件は_使用量が_0_のときだけ受け付け_その分だけ長く待たせる() {
        let start = Instant::now();
        let quota = quota(&limits(), start);
        keep(quota.charge(cost(400, 1), None, start)).unwrap();
        let after = |secs| start + Duration::from_secs(secs);
        assert!(quota.charge(cost(1, 1), None, after(30)).is_err());
        assert!(quota.charge(cost(400, 1), None, after(39)).is_err());
        keep(quota.charge(cost(400, 1), None, after(40))).unwrap();
    }

    #[test]
    fn 一日の保存量は_バイト数の合計で制限し_一日かけて回復する() {
        let start = Instant::now();
        let quota = quota(&limits(), start);
        let accept = |now| accepted(|| keep(quota.charge(cost(0, MANY_BYTES), None, now)).is_ok());
        assert_eq!(accept(start), 24);
        let refused = keep(quota.charge(cost(0, MANY_BYTES), None, start)).unwrap_err();
        assert!(matches!(refused, StorageRefusal::DailyAmount(_)));
        let WaitMillis(wait) = refused.wait().unwrap();
        assert!((3_600_000..=3_600_001).contains(&wait), "{wait}");
        assert_eq!(accept(start + HOUR * 5), 5);
        assert_eq!(accept(start + HOUR * 5 + DAY), 24);
    }

    #[test]
    fn 上限を_0_にすれば_書き込みの量を制限しない() {
        let start = Instant::now();
        let quota = Quota::unlimited();
        let huge = cost(usize::MAX, usize::MAX);
        assert_eq!(
            accepted(|| keep(quota.charge(huge, None, start)).is_ok()),
            100_000
        );
    }

    #[test]
    fn 保存しなかったイベントの分は_使用量へ戻す() {
        let start = Instant::now();
        let quota = quota(&limits(), start);
        for _ in 0..1000 {
            let charge = quota.charge(cost(100, 24 * MANY_BYTES), None, start);
            assert!(quota.charge(cost(1, 1), None, start).is_err());
            drop(charge.unwrap());
        }
        keep(quota.charge(cost(100, 24 * MANY_BYTES), None, start)).unwrap();
        assert!(quota.charge(cost(1, 1), None, start).is_err());
    }

    #[test]
    fn 拒否した分は_どちらの使用量にも数えない() {
        let start = Instant::now();
        let quota = quota(&limits(), start);
        keep(quota.charge(cost(100, 1), None, start)).unwrap();
        for _ in 0..1000 {
            assert!(quota.charge(cost(10, MANY_BYTES), None, start).is_err());
        }
        let later = start + Duration::from_secs(10);
        keep(quota.charge(cost(100, 23 * MANY_BYTES), None, later)).unwrap();
    }

    #[test]
    fn 空きが少ないときは_大きいイベントから先に拒否する() {
        const LEFT: usize = 8 * MANY_BYTES;
        let start = Instant::now();
        let quota = quota(&limits(), start);
        let charge = |cost| keep(quota.charge(cost, scarce(LEFT), start));
        assert_eq!(
            charge(bulky(129 * KIB)),
            Err(StorageRefusal::LargeWhileScarce)
        );
        assert_eq!(charge(bulky(128 * KIB)), Ok(()));
        assert_eq!(charge(bulky(1)), Err(StorageRefusal::LargeWhileScarce));
        assert_eq!(charge(cost(0, 800 * KIB)), Ok(()));
        assert_eq!(charge(cost(0, 96 * KIB)), Ok(()));
        for cost in [cost(0, 1), bulky(1)] {
            assert_eq!(charge(cost), Err(StorageRefusal::ShareWhileScarce));
        }
    }

    #[test]
    fn 空きが少なくなる前に多く保存した接続元は_使用量が減るまで拒否し_ほかは受け付ける() {
        let left = scarce(8 * MANY_BYTES);
        let start = Instant::now();
        let (heavy, light) = (quota(&limits(), start), quota(&limits(), start));
        keep(heavy.charge(cost(1, 3 * MANY_BYTES), None, start)).unwrap();
        let short = cost(1, KIB);
        assert!(heavy.charge(short, left, start).is_err());
        assert!(heavy.charge(short, left, start + DAY).is_err());
        keep(light.charge(short, left, start)).unwrap();
        keep(heavy.charge(short, left, start + DAY * 3)).unwrap();
        keep(heavy.charge(short, None, start)).unwrap();
    }

    #[test]
    fn 空きが無くなっても_削除依頼は専用の領域に応じて受け付ける() {
        let start = Instant::now();
        let quota = quota(&limits(), start);
        keep(quota.charge(cost(0, 24 * MANY_BYTES), None, start)).unwrap();
        let charge = |cost, now| keep(quota.charge(cost, scarce(0), now));
        assert_eq!(
            charge(cost(0, 1), start),
            Err(StorageRefusal::ShareWhileScarce)
        );
        let deletions = |now| accepted(|| charge(deletion(64 * KIB), now).is_ok());
        assert_eq!(deletions(start), 32);
        assert_eq!(deletions(start + DAY), 32);
        assert!(charge(cost(0, 1), start + DAY).is_err());
        drop(quota.charge(deletion(MANY_BYTES), scarce(0), start + DAY * 2));
        assert_eq!(deletions(start + DAY * 2), 32);
    }

    #[test]
    fn 接続元_1_つが接続し直しながら送り続けても_空きを使い切れない() {
        const DAYS: u32 = 30;
        let start = Instant::now();
        let unlimited = Limits {
            max_stored_mib_per_day_per_ip: 0,
            write_cost_per_sec_per_ip: 0,
            ..limits()
        };
        for limits in [limits(), unlimited] {
            let limits = Arc::new(UsageLimits::per_source(&limits, WRITE_QUEUE));
            let mut usage = Arc::new(Usage::new(Arc::clone(&limits), start));
            let mut left = 200 * MANY_BYTES;
            for quarter_of_hour in 0..DAYS * 24 * 4 {
                let now = start + HOUR / 4 * quarter_of_hour;
                if usage.secs_until_forgettable(now) <= 0.0 {
                    usage = Arc::new(Usage::new(Arc::clone(&limits), now));
                }
                let quota = Quota::new(Arc::clone(&usage), None);
                for bytes in [128 * KIB, 16 * KIB, KIB] {
                    while keep(quota.charge(cost(0, bytes), scarce(left), now)).is_ok() {
                        left -= bytes;
                    }
                }
            }
            assert!(left > 2 * MANY_BYTES, "{left}");
        }
    }

    #[test]
    fn ネットワーク全体の上限は_接続元_1_つの上限の倍数になる() {
        let start = Instant::now();
        let limits = limits();
        let network = usage(UsageLimits::per_network(&limits, WRITE_QUEUE), start);
        let quotas: Vec<Quota> = (0..10)
            .map(|_| {
                let source = usage(UsageLimits::per_source(&limits, WRITE_QUEUE), start);
                Quota::new(source, Some(Arc::clone(&network)))
            })
            .collect();
        let total = |take: &dyn Fn(&Quota) -> bool| -> usize {
            quotas.iter().map(|quota| accepted(|| take(quota))).sum()
        };
        assert_eq!(total(&|quota| quota.take_event(start).is_ok()), 24);
        assert_eq!(total(&|quota| quota.take_request(start).is_ok()), 96);
        let write = |quota: &Quota, cost| keep(quota.charge(cost, None, start)).is_ok();
        assert_eq!(total(&|quota| write(quota, cost(10, 1))), 30);
        assert_eq!(total(&|quota| write(quota, cost(0, MANY_BYTES))), 71);
    }

    #[test]
    fn 使用量が_0_に戻るまでの時間だけ_状態を残す必要がある() {
        let start = Instant::now();
        let usage = usage(UsageLimits::per_source(&limits(), WRITE_QUEUE), start);
        let quota = Quota::new(Arc::clone(&usage), None);
        assert_eq!(usage.secs_until_forgettable(start), 0.0);
        quota.take_request(start).unwrap();
        assert_eq!(usage.secs_until_forgettable(start), 1.0 / 16.0);
        keep(quota.charge(cost(50, 1), None, start)).unwrap();
        assert_eq!(usage.secs_until_forgettable(start), 5.0);
        keep(quota.charge(cost(0, MANY_BYTES), None, start)).unwrap();
        let secs = usage.secs_until_forgettable(start);
        assert!((3600.0..3601.0).contains(&secs), "{secs}");
        assert_eq!(usage.secs_until_forgettable(start + HOUR * 2), 0.0);
    }

    #[test]
    fn 複数のスレッドから同時に使っても_合計が上限を超えない() {
        let start = Instant::now();
        let limits = Limits {
            event_burst: 5000,
            ..limits()
        };
        let quota = quota(&limits, start);
        let total: usize = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..4)
                .map(|_| scope.spawn(|| accepted(|| quota.take_event(start).is_ok())))
                .collect();
            threads
                .into_iter()
                .map(|thread| thread.join().unwrap())
                .sum()
        });
        assert_eq!(total, 10_000);
    }

    #[test]
    fn 短い投稿とプロフィールとフォローリストと削除依頼を_大きいイベントと区別する() {
        let cost = |kind, tags: usize, content_len: usize| {
            let tags = vec![vec!["p".to_owned(), "a".repeat(64)]; tags];
            let event = SigningKey::from_seed(1).sign_event(1, kind, tags, "x".repeat(content_len));
            let mut json = Vec::new();
            event.write_json(&mut json);
            StorageCost::of(&event, &json)
        };
        assert!(cost(1, 20, 500).is_essential);
        assert!(!cost(1, 0, 10_000).is_essential);
        assert!(!cost(1, 200, 0).is_essential);
        for kind in [0, 3, 5, 62, 10002] {
            assert!(cost(kind, 1_000, 0).is_essential, "{kind}");
        }
        assert!(cost(3, 1_700, 0).units < Limits::default().write_cost_burst_per_ip as usize / 10);
    }

    #[test]
    fn 消去依頼は_空きが無くても受け付け_続けて送れる回数を書き込みコストで制限する() {
        let start = Instant::now();
        let request = SigningKey::from_seed(1).sign_event(1, 62, vec![], "");
        let mut json = Vec::new();
        request.write_json(&mut json);
        let as_ordinary_event = StorageCost::of(&request, &json);
        let as_vanish_request = StorageCost::of_vanish_request(&request, &json);

        let full = scarce(0);
        let quota = quota(&Limits::default(), start);
        let refused = keep(quota.charge(as_ordinary_event, full, start));
        assert_eq!(refused, Err(StorageRefusal::ShareWhileScarce));
        let charge = |now| keep(quota.charge(as_vanish_request, full, now));
        let burst = accepted(|| charge(start).is_ok());
        assert!((15..=20).contains(&burst), "{burst}");
        assert!(matches!(charge(start), Err(StorageRefusal::WriteCost(_))));
        assert_eq!(charge(start + Duration::from_secs(3)), Ok(()));
    }

    #[test]
    fn 書き込みコストの上限が小さくても_消去依頼を受け付ける() {
        let start = Instant::now();
        let request = SigningKey::from_seed(1).sign_event(1, 62, vec![], "");
        let quota = quota(&limits(), start);
        let cost = StorageCost::of_vanish_request(&request, b"");
        assert!(cost.units > 100);
        assert_eq!(keep(quota.charge(cost, None, start)), Ok(()));
    }

    #[test]
    fn 拒否の文言は_どの上限かを区別できる() {
        let refusals = [
            StorageRefusal::WriteCost(WaitMillis(1)),
            StorageRefusal::DailyAmount(WaitMillis(1)),
            StorageRefusal::LargeWhileScarce,
            StorageRefusal::ShareWhileScarce,
        ];
        let texts: std::collections::BTreeSet<String> =
            refusals.iter().map(ToString::to_string).collect();
        assert_eq!(texts.len(), refusals.len());
        assert!(texts.iter().all(|text| text.starts_with("rate-limited: ")));
    }

    fn live_event(content_len: usize) -> LiveEvent {
        let event = SigningKey::from_seed(1).sign_event(1, 1, vec![], "x".repeat(content_len));
        let mut json = Vec::new();
        event.write_json(&mut json);
        LiveEvent {
            event,
            body: EventBody::from_json(json, &MemoryTotal::default()),
        }
    }

    struct Queue {
        total: EventBudget,
        network: Arc<Usage>,
        per_source: Arc<UsageLimits>,
    }

    impl Queue {
        fn new(bytes: usize) -> Self {
            let limits = limits();
            Self {
                total: EventBudget::new(bytes),
                network: usage(UsageLimits::per_network(&limits, bytes), Instant::now()),
                per_source: Arc::new(UsageLimits::per_source(&limits, bytes)),
            }
        }

        fn source(&self) -> Arc<Usage> {
            Arc::new(Usage::new(Arc::clone(&self.per_source), Instant::now()))
        }

        fn source_in_network(&self) -> Quota {
            Quota::new(self.source(), Some(Arc::clone(&self.network)))
        }

        fn source_elsewhere(&self) -> Quota {
            Quota::new(self.source(), None)
        }

        fn fill(&self, quota: &Quota, event: &LiveEvent) -> Vec<EventReservation> {
            std::iter::from_fn(|| quota.try_reserve(&self.total, event).ok()).collect()
        }

        fn full_share_for(&self, quota: &Quota, event: &LiveEvent) -> Option<WriteQueueShare> {
            quota.try_reserve(&self.total, event).err()
        }
    }

    fn poll<F: Future>(waiting: Pin<&mut F>) -> Poll<F::Output> {
        waiting.poll(&mut Context::from_waker(Waker::noop()))
    }

    #[test]
    fn 書き込みを待つイベントが占有できる枠は_接続元とネットワークごとに限られる() {
        let event = live_event(1000);
        let queue = Queue::new(event.memory_estimate() * 32);
        let sources: Vec<Quota> = (0..4).map(|_| queue.source_in_network()).collect();
        let held: Vec<_> = sources
            .iter()
            .map(|source| queue.fill(source, &event))
            .collect();
        let counts: Vec<usize> = held.iter().map(Vec::len).collect();
        assert_eq!(counts, [4, 4, 0, 0]);
        let full = [&sources[0], &sources[2]].map(|source| queue.full_share_for(source, &event));
        let expected = [WriteQueueShare::Source, WriteQueueShare::Network];
        assert_eq!(full, expected.map(Some));
        let elsewhere: Vec<_> = (0..10)
            .map(|_| queue.fill(&queue.source_elsewhere(), &event))
            .collect();
        let counts: Vec<usize> = elsewhere.iter().map(Vec::len).collect();
        assert_eq!(counts, [4, 4, 4, 4, 4, 4, 0, 0, 0, 0]);
        let full = queue.full_share_for(&queue.source_elsewhere(), &event);
        assert_eq!(full, Some(WriteQueueShare::Relay));
        drop((held, elsewhere));
        assert!(queue.total.is_unused() && !queue.network.has_queued_events());
        assert_eq!(queue.fill(&sources[3], &event).len(), 4);
    }

    #[test]
    fn 接続元の枠より大きいイベントも_待機中のイベントが無ければ受け付ける() {
        let large = live_event(100_000);
        let small = live_event(0);
        for queue_bytes in [
            1,
            1000,
            large.memory_estimate(),
            large.memory_estimate() * 2,
        ] {
            let queue = Queue::new(queue_bytes);
            let quota = queue.source_in_network();
            for _ in 0..3 {
                let held = queue.fill(&quota, &large);
                assert_eq!(held.len(), 1, "{queue_bytes}");
                assert!(quota.try_reserve(&queue.total, &small).is_err());
                drop(held);
                let held = quota.try_reserve(&queue.total, &small).unwrap();
                let mut waiting = pin!(quota.reserve(&queue.total, &large));
                assert!(poll(waiting.as_mut()).is_pending());
                drop(held);
                assert!(poll(waiting.as_mut()).is_ready());
            }
            assert!(queue.total.is_unused() && !quota.source.has_queued_events());
        }
    }

    #[test]
    fn 同じ接続元の待機は届いた順に解け_ほかの接続元を待たせない() {
        let event = live_event(1000);
        let small = live_event(0);
        let queue = Queue::new(event.memory_estimate() * 32);
        let quota = queue.source_in_network();
        let mut held = queue.fill(&quota, &event);
        let large = live_event(2000);
        let mut first = pin!(quota.reserve(&queue.total, &large));
        let mut second = pin!(quota.reserve(&queue.total, &small));
        let mut third = pin!(quota.reserve(&queue.total, &small));
        assert!(poll(first.as_mut()).is_pending());
        assert!(poll(second.as_mut()).is_pending());
        assert!(poll(third.as_mut()).is_pending());
        for other in [queue.source_in_network(), queue.source_elsewhere()] {
            assert!(other.try_reserve(&queue.total, &event).is_ok());
        }
        held.pop();
        assert!(poll(second.as_mut()).is_pending());
        assert!(poll(first.as_mut()).is_pending());
        assert!(quota.try_reserve(&queue.total, &small).is_err());
        held.pop();
        assert!(poll(third.as_mut()).is_pending());
        let Poll::Ready(Some(first)) = poll(first.as_mut()) else {
            panic!("先に待ち始めたほうが先に進むはず");
        };
        drop(first);
        assert!(poll(second.as_mut()).is_ready());
        assert!(poll(third.as_mut()).is_ready());
    }

    #[test]
    fn 待機をやめると_途中まで確保した枠を返し_後ろの待機が進む() {
        let event = live_event(1000);
        let queue = Queue::new(event.memory_estimate() * 32);
        let quota = queue.source_in_network();
        let held_by_others = queue.total.try_reserve(usize::MAX).unwrap();
        {
            let mut abandoned = Box::pin(quota.reserve(&queue.total, &event));
            let mut kept = pin!(quota.reserve(&queue.total, &event));
            assert!(poll(abandoned.as_mut()).is_pending());
            assert!(poll(kept.as_mut()).is_pending());
            assert!(quota.source.has_queued_events());
            drop(abandoned);
            drop(held_by_others);
            assert!(poll(kept.as_mut()).is_ready());
        }
        assert!(queue.total.is_unused());
        assert!(!quota.source.has_queued_events() && !queue.network.has_queued_events());
    }
}
