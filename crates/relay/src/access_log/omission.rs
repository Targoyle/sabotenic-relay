use std::collections::HashMap;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::time::Instant;

use crate::admission::SourceKey;
use crate::client_address::Source;
use crate::rate::{RateLimit, TokenBucket};

const REPORT_EVERY: Duration = Duration::from_secs(10);
const MAX_SOURCES: usize = 16_384;

#[derive(Debug, Clone)]
pub(super) struct LineLimiter {
    rate: RateLimit,
    sources: Arc<Mutex<HashMap<SourceKey, SourceLines>>>,
}

#[derive(Debug)]
struct SourceLines {
    rate: TokenBucket,
    last_line_at: Instant,
    omission: Option<(Instant, Omission)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Omission {
    pub(super) count: u64,
    pub(super) first_unix_millis: u64,
    pub(super) last_unix_millis: u64,
}

impl Omission {
    fn and_one_more(self, unix_millis: u64) -> Self {
        Self {
            count: self.count.saturating_add(1),
            last_unix_millis: unix_millis,
            ..self
        }
    }
}

impl LineLimiter {
    pub(super) fn new(rate: RateLimit) -> Self {
        Self {
            rate,
            sources: Arc::default(),
        }
    }

    pub(super) fn allows_line(&self, source: Source, now: Instant, unix_millis: u64) -> bool {
        if self.rate.per_sec == 0 {
            return true;
        }
        let key = SourceKey::from(source);
        let mut sources = self.lock();
        if sources.len() >= MAX_SOURCES && !sources.contains_key(&key) {
            return true;
        }
        let lines = sources.entry(key).or_insert_with(|| SourceLines {
            rate: TokenBucket::new(self.rate, now),
            last_line_at: now,
            omission: None,
        });
        lines.last_line_at = now;
        let is_allowed = lines.rate.take(now).is_ok();
        if !is_allowed {
            let one = Omission {
                count: 1,
                first_unix_millis: unix_millis,
                last_unix_millis: unix_millis,
            };
            lines.omission = Some(match lines.omission {
                Some((since, omission)) => (since, omission.and_one_more(unix_millis)),
                None => (now, one),
            });
        }
        is_allowed
    }

    pub(super) fn take_due(&self, now: Instant) -> Vec<(SourceKey, Omission)> {
        self.take_if(|since| now.saturating_duration_since(since) >= REPORT_EVERY)
    }

    pub(super) fn take_all(&self) -> Vec<(SourceKey, Omission)> {
        self.take_if(|_| true)
    }

    fn take_if(&self, is_due: impl Fn(Instant) -> bool) -> Vec<(SourceKey, Omission)> {
        let mut sources = self.lock();
        sources
            .iter_mut()
            .filter_map(|(key, lines)| {
                let (_, omission) = lines.omission.take_if(|(since, _)| is_due(*since))?;
                Some((*key, omission))
            })
            .collect()
    }

    pub(super) fn forget_quiet_sources(&self, now: Instant) {
        let refilled_after = self.rate.burst.div_ceil(self.rate.per_sec.max(1));
        let refilled_after = Duration::from_secs(u64::from(refilled_after));
        self.lock().retain(|_, lines| {
            let quiet_for = now.saturating_duration_since(lines.last_line_at);
            lines.omission.is_some() || quiet_for < refilled_after
        });
    }

    pub(super) fn has_omissions(&self) -> bool {
        self.lock().values().any(|lines| lines.omission.is_some())
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<SourceKey, SourceLines>> {
        self.sources.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub(super) fn text_of(key: SourceKey) -> String {
    let v6_prefix = |bits: u64, len: u32| {
        let first = Ipv6Addr::from_bits(u128::from(bits) << (128 - len));
        format!("{first}/{len}")
    };
    match key {
        SourceKey::V4(bits) => Ipv4Addr::from_bits(bits).to_string(),
        SourceKey::V6First64Bits(bits) => v6_prefix(bits, 64),
        SourceKey::V6First48Bits(bits) => v6_prefix(bits, 48),
        #[cfg(unix)]
        SourceKey::UnixSocket => Source::UnixSocket.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use super::*;

    const RATE: RateLimit = RateLimit {
        per_sec: 10,
        burst: 20,
    };

    fn source(text: &str) -> Source {
        text.parse::<IpAddr>().unwrap().into()
    }

    fn allowed(limiter: &LineLimiter, source: Source, now: Instant, times: usize) -> usize {
        (0..times)
            .filter(|_| limiter.allows_line(source, now, 5))
            .count()
    }

    #[test]
    fn 接続元ごとに_バーストの分と_1_秒あたりの行数までを許可する() {
        let limiter = LineLimiter::new(RATE);
        let (first, other) = (source("192.0.2.1"), source("192.0.2.2"));
        let start = Instant::now();
        assert_eq!(allowed(&limiter, first, start, 100), 20);
        assert_eq!(allowed(&limiter, other, start, 15), 15);
        let later = start + Duration::from_secs(1);
        assert_eq!(allowed(&limiter, first, later, 100), 10);
        assert_eq!(allowed(&limiter, other, later, 100), 15);
    }

    #[test]
    fn ipv6_は先頭の_64_ビットが同じならまとめて数える() {
        let limiter = LineLimiter::new(RATE);
        let now = Instant::now();
        assert_eq!(
            allowed(&limiter, source("2001:db8:1:2::1"), now, 100),
            RATE.burst as usize
        );
        assert_eq!(allowed(&limiter, source("2001:db8:1:2:3::"), now, 100), 0);
        let [(key, omission)] = limiter.take_all()[..] else {
            panic!("省略の記録は 1 件のはず");
        };
        assert_eq!(text_of(key), "2001:db8:1:2::/64");
        let network = SourceKey::V6First48Bits(0x2001_0db8_0001);
        assert_eq!(text_of(network), "2001:db8:1::/48");
        assert_eq!(omission.count, 180);
    }

    #[test]
    fn 省略した件数と期間は_最初の省略から一定時間後に_1_件にまとめて返す() {
        let limiter = LineLimiter::new(RATE);
        let source = source("192.0.2.1");
        let start = Instant::now();
        assert_eq!(allowed(&limiter, source, start, 20), 20);
        assert!(!limiter.has_omissions());
        for millis in 1..=5 {
            assert!(!limiter.allows_line(source, start, millis));
        }
        assert!(limiter.has_omissions());
        assert_eq!(limiter.take_due(start + REPORT_EVERY / 2), []);
        let expected = Omission {
            count: 5,
            first_unix_millis: 1,
            last_unix_millis: 5,
        };
        let due = limiter.take_due(start + REPORT_EVERY);
        assert_eq!(due, [(SourceKey::from(source), expected)]);
        assert_eq!(text_of(due[0].0), "192.0.2.1");
        assert!(!limiter.has_omissions());
        assert_eq!(limiter.take_all(), []);
    }

    #[test]
    fn 静かになった接続元は忘れ_省略を報告していない接続元は残す() {
        let limiter = LineLimiter::new(RATE);
        let (quiet, flooding) = (source("192.0.2.1"), source("192.0.2.2"));
        let start = Instant::now();
        allowed(&limiter, quiet, start, 20);
        allowed(&limiter, flooding, start, 21);
        limiter.forget_quiet_sources(start + Duration::from_secs(1));
        assert_eq!(limiter.lock().len(), 2);
        limiter.forget_quiet_sources(start + Duration::from_secs(2));
        assert_eq!(limiter.lock().len(), 1);
        assert_eq!(limiter.take_all()[0].0, flooding.into());
        limiter.forget_quiet_sources(start + Duration::from_secs(2));
        assert_eq!(limiter.lock().len(), 0);
    }

    #[test]
    fn 数える接続元の数には上限があり_超えた分は制限せずに記録する() {
        let limiter = LineLimiter::new(RATE);
        let now = Instant::now();
        for bits in 0..MAX_SOURCES as u32 {
            let source = IpAddr::from(Ipv4Addr::from_bits(bits)).into();
            assert!(limiter.allows_line(source, now, 0));
        }
        let extra = source("2001:db8::1");
        assert_eq!(allowed(&limiter, extra, now, 100), 100);
        assert_eq!(limiter.lock().len(), MAX_SOURCES);
        let known = source("0.0.0.1");
        assert_eq!(allowed(&limiter, known, now, 100), 19);
    }

    #[test]
    fn 頻度が_0_なら制限しない() {
        let limiter = LineLimiter::new(RateLimit {
            per_sec: 0,
            burst: 0,
        });
        let source = source("192.0.2.1");
        assert_eq!(allowed(&limiter, source, Instant::now(), 1000), 1000);
        assert!(!limiter.has_omissions());
        assert_eq!(limiter.lock().len(), 0);
    }
}
