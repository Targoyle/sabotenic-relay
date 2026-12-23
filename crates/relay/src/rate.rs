use tokio::time::Instant;

use crate::quota::Quota;

const MILLI: u64 = 1000;

#[derive(Debug, Clone, Copy)]
pub struct RateLimit {
    pub per_sec: u32,
    pub burst: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WaitMillis(pub u64);

#[derive(Debug)]
pub struct TokenBucket {
    limit: RateLimit,
    milli_tokens: u64,
    refilled_at: Instant,
}

impl TokenBucket {
    pub fn new(limit: RateLimit, now: Instant) -> Self {
        Self {
            limit,
            milli_tokens: u64::from(limit.burst) * MILLI,
            refilled_at: now,
        }
    }

    pub fn take(&mut self, now: Instant) -> Result<(), WaitMillis> {
        if self.limit.per_sec == 0 {
            return Ok(());
        }
        self.refill(now);
        match self.milli_tokens.checked_sub(MILLI) {
            Some(rest) => {
                self.milli_tokens = rest;
                Ok(())
            }
            None => {
                let missing = MILLI - self.milli_tokens;
                Err(WaitMillis(missing.div_ceil(u64::from(self.limit.per_sec))))
            }
        }
    }

    fn refill(&mut self, now: Instant) {
        let elapsed = now.saturating_duration_since(self.refilled_at);
        let millis = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
        if millis == 0 {
            return;
        }
        let gained = millis.saturating_mul(u64::from(self.limit.per_sec));
        let full = u64::from(self.limit.burst) * MILLI;
        self.milli_tokens = self.milli_tokens.saturating_add(gained).min(full);
        self.refilled_at += std::time::Duration::from_millis(millis);
    }
}

#[derive(Debug)]
pub struct ClientRate {
    connection: TokenBucket,
    quota: Quota,
    take_from_quota: fn(&Quota, Instant) -> Result<(), WaitMillis>,
}

impl ClientRate {
    pub fn of_events(limit: RateLimit, quota: Quota, now: Instant) -> Self {
        Self {
            connection: TokenBucket::new(limit, now),
            quota,
            take_from_quota: Quota::take_event,
        }
    }

    pub fn of_requests(limit: RateLimit, quota: Quota, now: Instant) -> Self {
        Self {
            connection: TokenBucket::new(limit, now),
            quota,
            take_from_quota: Quota::take_request,
        }
    }

    pub fn take(&mut self, now: Instant) -> Result<(), WaitMillis> {
        self.connection.take(now)?;
        (self.take_from_quota)(&self.quota, now)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn バースト上限を使い切ると時間経過まで拒否する() {
        let start = Instant::now();
        let limit = RateLimit {
            per_sec: 10,
            burst: 3,
        };
        let mut bucket = TokenBucket::new(limit, start);
        assert_eq!(
            [(); 4].map(|()| bucket.take(start).is_ok()),
            [true, true, true, false]
        );
        assert!(bucket.take(start + Duration::from_millis(99)).is_err());
        assert!(bucket.take(start + Duration::from_millis(100)).is_ok());
        assert!(bucket.take(start + Duration::from_millis(100)).is_err());
    }

    #[test]
    fn 長時間アイドルでもバースト上限を超えない() {
        let start = Instant::now();
        let limit = RateLimit {
            per_sec: 10,
            burst: 2,
        };
        let mut bucket = TokenBucket::new(limit, start);
        let later = start + Duration::from_secs(86_400 * 365);
        assert_eq!(
            [(); 3].map(|()| bucket.take(later).is_ok()),
            [true, true, false]
        );
    }

    #[test]
    fn 短い間隔で拒否され続けても補充速度は変わらない() {
        let start = Instant::now();
        let limit = RateLimit {
            per_sec: 1,
            burst: 1,
        };
        let mut bucket = TokenBucket::new(limit, start);
        assert!(bucket.take(start).is_ok());
        let allowed = (1..=3_500_000_u64)
            .step_by(300)
            .filter(|micros| bucket.take(start + Duration::from_micros(*micros)).is_ok())
            .count();
        assert_eq!(allowed, 3);
    }

    #[test]
    fn 拒否時に返る待機時間だけ待てば次は通過する() {
        let start = Instant::now();
        for (per_sec, after) in [(1, 0), (3, 0), (7, 250), (10_000, 0)] {
            let mut bucket = TokenBucket::new(RateLimit { per_sec, burst: 1 }, start);
            assert_eq!(bucket.take(start), Ok(()));
            let now = start + Duration::from_micros(after);
            let Err(WaitMillis(wait)) = bucket.take(now) else {
                panic!("拒否するはず");
            };
            assert!(wait > 0);
            let almost = now + Duration::from_millis(wait - 1);
            assert!(wait == 1 || bucket.take(almost).is_err());
            assert_eq!(bucket.take(now + Duration::from_millis(wait)), Ok(()));
        }
    }

    #[test]
    fn 零は無制限() {
        let start = Instant::now();
        let limit = RateLimit {
            per_sec: 0,
            burst: 0,
        };
        let mut bucket = TokenBucket::new(limit, start);
        assert!((0..10_000).all(|_| bucket.take(start).is_ok()));
    }
}
