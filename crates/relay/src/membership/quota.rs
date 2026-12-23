use std::collections::HashMap;
use std::hash::Hash;
use std::time::Duration;

use tokio::time::Instant;

use crate::admission::SourceKey;
use crate::moderation::Key;
use crate::rate::WaitMillis;

pub trait QuotaKey: Copy + Eq + Hash {
    fn network(&self) -> Option<Self>;
}

impl QuotaKey for SourceKey {
    fn network(&self) -> Option<Self> {
        SourceKey::network(*self)
    }
}

impl QuotaKey for Key {
    fn network(&self) -> Option<Self> {
        None
    }
}

#[derive(Debug, Clone, Copy)]
pub struct QuotaLimit {
    pub uses: u32,
    pub window: Duration,
    pub keys: usize,
    pub keys_per_network: usize,
    pub when_full: WhenFull,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhenFull {
    RefuseNewKeys,
    ForgetOldestKey,
}

#[derive(Debug)]
pub struct Quota<K> {
    limit: QuotaLimit,
    used: HashMap<K, Used>,
}

#[derive(Debug, Clone, Copy)]
struct Used {
    since: Instant,
    times: u32,
}

impl<K: QuotaKey> Quota<K> {
    pub fn new(limit: QuotaLimit) -> Self {
        Self {
            limit,
            used: HashMap::new(),
        }
    }

    pub fn check(&mut self, key: &K, now: Instant) -> Result<(), WaitMillis> {
        let window = self.limit.window;
        if self
            .used
            .get(key)
            .is_some_and(|used| is_over(used, window, now))
        {
            self.used.remove(key);
        }
        match self.used.get(key) {
            Some(used) if used.times >= self.limit.uses => Err(until_over(used, window, now)),
            Some(_) => Ok(()),
            None => match self.limit.when_full {
                WhenFull::RefuseNewKeys => self.make_room(key, now),
                WhenFull::ForgetOldestKey => Ok(()),
            },
        }
    }

    pub fn spend(&mut self, key: K, now: Instant) {
        let unused = Used {
            since: now,
            times: 0,
        };
        if self.used.len() >= self.limit.keys && !self.used.contains_key(&key) {
            match self.limit.when_full {
                WhenFull::RefuseNewKeys => return,
                WhenFull::ForgetOldestKey => self.forget_oldest(),
            }
        }
        let used = self.used.entry(key).or_insert(unused);
        used.times = used.times.saturating_add(1);
    }

    fn forget_oldest(&mut self) {
        let oldest = self.used.iter().min_by_key(|(_, used)| used.since);
        if let Some(oldest) = oldest.map(|(key, _)| *key) {
            self.used.remove(&oldest);
        }
    }

    fn make_room(&mut self, key: &K, now: Instant) -> Result<(), WaitMillis> {
        let QuotaLimit {
            window,
            keys,
            keys_per_network,
            ..
        } = self.limit;
        let network = key.network();
        if network.is_none() && self.used.len() < keys {
            return Ok(());
        }
        self.used.retain(|_, used| !is_over(used, window, now));
        if network.is_some() {
            let of_network = |(known, _): &(&K, &Used)| known.network() == network;
            let of_network = self.used.iter().filter(of_network).map(|(_, used)| used);
            wait_for_room(of_network, keys_per_network, window, now)?;
        }
        wait_for_room(self.used.values(), keys, window, now)
    }
}

#[derive(Debug)]
pub struct SourceQuota {
    of_sources: Quota<SourceKey>,
    of_networks: Quota<SourceKey>,
}

impl SourceQuota {
    pub fn new(of_one: QuotaLimit, sources_per_network: u32) -> Self {
        let of_network = QuotaLimit {
            uses: of_one.uses.saturating_mul(sources_per_network),
            ..of_one
        };
        Self {
            of_sources: Quota::new(of_one),
            of_networks: Quota::new(of_network),
        }
    }

    pub fn check(&mut self, source: &SourceKey, now: Instant) -> Result<(), WaitMillis> {
        self.of_sources.check(source, now)?;
        match source.network() {
            Some(network) => self.of_networks.check(&network, now),
            None => Ok(()),
        }
    }

    pub fn spend(&mut self, source: SourceKey, now: Instant) {
        self.of_sources.spend(source, now);
        if let Some(network) = source.network() {
            self.of_networks.spend(network, now);
        }
    }
}

fn wait_for_room<'a>(
    used: impl Iterator<Item = &'a Used> + Clone,
    most: usize,
    window: Duration,
    now: Instant,
) -> Result<(), WaitMillis> {
    if used.clone().count() < most {
        return Ok(());
    }
    match used.min_by_key(|used| used.since) {
        Some(first) => Err(until_over(first, window, now)),
        None => Ok(()),
    }
}

fn is_over(used: &Used, window: Duration, now: Instant) -> bool {
    now.saturating_duration_since(used.since) >= window
}

fn until_over(used: &Used, window: Duration, now: Instant) -> WaitMillis {
    let left = window.saturating_sub(now.saturating_duration_since(used.since));
    WaitMillis(u64::try_from(left.as_millis()).unwrap_or(u64::MAX).max(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: Duration = Duration::from_secs(60);

    impl QuotaKey for u8 {
        fn network(&self) -> Option<Self> {
            (*self >= 10).then_some(*self / 10)
        }
    }

    fn quota() -> Quota<u8> {
        Quota::new(QuotaLimit {
            uses: 3,
            window: WINDOW,
            keys: 2,
            keys_per_network: 2,
            when_full: WhenFull::RefuseNewKeys,
        })
    }

    #[test]
    fn 回数を使い切ると_最初の_1_回から一定時間がたつまで断る() {
        let mut quota = quota();
        let start = Instant::now();
        for second in 0..3 {
            let now = start + Duration::from_secs(second);
            assert_eq!(quota.check(&1, now), Ok(()));
            quota.spend(1, now);
        }
        let now = start + Duration::from_secs(20);
        assert_eq!(quota.check(&1, now), Err(WaitMillis(40_000)));
        assert_eq!(quota.check(&2, now), Ok(()));
        assert_eq!(quota.check(&1, start + WINDOW), Ok(()));
        quota.spend(1, start + WINDOW);
        assert_eq!(quota.check(&1, start + WINDOW), Ok(()));
    }

    #[test]
    fn 使わなければ_何度確認しても減らない() {
        let mut quota = quota();
        let now = Instant::now();
        for _ in 0..10 {
            assert_eq!(quota.check(&1, now), Ok(()));
        }
        assert!(quota.used.is_empty());
    }

    #[test]
    fn 記録できる数を超えると_新しい相手を断り_古い記録が期限を過ぎると受け付ける() {
        let mut quota = quota();
        let start = Instant::now();
        quota.spend(1, start);
        quota.spend(2, start + Duration::from_secs(10));
        let now = start + Duration::from_secs(20);
        assert_eq!(quota.check(&3, now), Err(WaitMillis(40_000)));
        assert_eq!(quota.check(&2, now), Ok(()));
        assert_eq!(quota.check(&3, start + WINDOW), Ok(()));
        assert_eq!(quota.used.len(), 1);
    }

    #[test]
    fn 新しい相手を断る設定では_確認せずに使っても_記録できる数を超えない() {
        let mut quota = quota();
        let now = Instant::now();
        for key in [1, 2, 3, 1] {
            quota.spend(key, now);
        }
        assert_eq!(quota.used.len(), 2);
        assert_eq!(quota.used[&1].times, 2);
    }

    #[test]
    fn 記録できる数を超えると最も古い記録を忘れる設定では_新しい相手を断らない() {
        let mut quota = Quota::new(QuotaLimit {
            uses: 1,
            window: WINDOW,
            keys: 2,
            keys_per_network: 1,
            when_full: WhenFull::ForgetOldestKey,
        });
        let start = Instant::now();
        for (second, key) in [(0, 10), (1, 11), (2, 12)] {
            let now = start + Duration::from_secs(second);
            assert_eq!(quota.check(&key, now), Ok(()));
            quota.spend(key, now);
        }
        let now = start + Duration::from_secs(3);
        assert_eq!(quota.used.len(), 2);
        assert_eq!(quota.check(&10, now), Ok(()));
        assert_eq!(quota.check(&11, now), Err(WaitMillis(58_000)));
        assert_eq!(quota.check(&12, now), Err(WaitMillis(59_000)));
        quota.spend(11, now);
        assert_eq!(quota.used.len(), 2);
    }

    #[test]
    fn 同じネットワークの記録が上限に達すると_そのネットワークの新しい相手だけを断る() {
        let mut quota = Quota::new(QuotaLimit {
            uses: 3,
            window: WINDOW,
            keys: 4,
            keys_per_network: 2,
            when_full: WhenFull::RefuseNewKeys,
        });
        let start = Instant::now();
        quota.spend(10, start);
        quota.spend(11, start + Duration::from_secs(10));
        let now = start + Duration::from_secs(20);
        assert_eq!(quota.check(&12, now), Err(WaitMillis(40_000)));
        for allowed in [10, 11, 20, 1] {
            assert_eq!(quota.check(&allowed, now), Ok(()), "{allowed}");
        }
        assert_eq!(quota.check(&12, start + WINDOW), Ok(()));
        quota.spend(20, now);
        quota.spend(21, now);
        quota.spend(1, now);
        assert_eq!(quota.check(&30, now), Err(WaitMillis(50_000)));
    }
}
