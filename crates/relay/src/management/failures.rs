use std::time::Duration;

use tokio::time::Instant;

use crate::admission::SourceKey;
use crate::client_address::Source;
use crate::membership::quota::{QuotaLimit, SourceQuota, WhenFull};
use crate::rate::WaitMillis;

pub const FAILURES_PER_SOURCE: u32 = 100;
const SOURCES_PER_NETWORK: u32 = 8;
const REMEMBERED_SOURCES: usize = 1024;
const PER_SOURCE: QuotaLimit = QuotaLimit {
    uses: FAILURES_PER_SOURCE,
    window: Duration::from_secs(60),
    keys: REMEMBERED_SOURCES,
    keys_per_network: REMEMBERED_SOURCES,
    when_full: WhenFull::ForgetOldestKey,
};

#[derive(Debug)]
pub struct FailedAuthorizations(SourceQuota);

impl Default for FailedAuthorizations {
    fn default() -> Self {
        Self(SourceQuota::new(PER_SOURCE, SOURCES_PER_NETWORK))
    }
}

impl FailedAuthorizations {
    pub fn check(&mut self, source: Source, now: Instant) -> Result<(), WaitMillis> {
        self.0.check(&SourceKey::from(source), now)
    }

    pub fn count(&mut self, source: Source, now: Instant) {
        self.0.spend(SourceKey::from(source), now);
    }
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use super::*;

    fn source(address: &str) -> Source {
        address.parse::<IpAddr>().unwrap().into()
    }

    fn fail(failures: &mut FailedAuthorizations, address: &str, times: u32, now: Instant) {
        for _ in 0..times {
            failures.check(source(address), now).unwrap();
            failures.count(source(address), now);
        }
    }

    #[test]
    fn 失敗が上限に達した接続元だけを_最初の失敗から_1_分がたつまで断る() {
        let mut failures = FailedAuthorizations::default();
        let start = Instant::now();
        fail(&mut failures, "192.0.2.1", FAILURES_PER_SOURCE, start);
        let now = start + Duration::from_secs(20);
        let refused = failures.check(source("192.0.2.1"), now);
        assert_eq!(refused, Err(WaitMillis(40_000)));
        assert_eq!(failures.check(source("192.0.2.2"), now), Ok(()));
        let later = start + PER_SOURCE.window;
        assert_eq!(failures.check(source("192.0.2.1"), later), Ok(()));
    }

    #[test]
    fn 先頭_48_ビットが同じ接続元の失敗の合計にも上限がある() {
        let mut failures = FailedAuthorizations::default();
        let now = Instant::now();
        for subnet in 0..SOURCES_PER_NETWORK {
            let address = format!("2001:db8:0:{subnet:x}::1");
            fail(&mut failures, &address, FAILURES_PER_SOURCE, now);
        }
        assert!(failures.check(source("2001:db8:0:ff::1"), now).is_err());
        assert_eq!(failures.check(source("2001:db8:1::1"), now), Ok(()));
        assert_eq!(failures.check(source("192.0.2.1"), now), Ok(()));
    }

    #[test]
    fn 失敗した接続元が記録できる数を超えても_失敗していない接続元を断らない() {
        let mut failures = FailedAuthorizations::default();
        let now = Instant::now();
        for network in 0..=REMEMBERED_SOURCES {
            let address = format!("2001:db8:{network:x}::1");
            fail(&mut failures, &address, 1, now);
        }
        for address in ["192.0.2.1", "2001:db8:ffff::1"] {
            assert_eq!(failures.check(source(address), now), Ok(()));
        }
    }
}
