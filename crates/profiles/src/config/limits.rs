use std::fmt::Display;
use std::ops::RangeInclusive;

use serde::Deserialize;

use super::{ConfigError, invalid};

const MAX_INTERVAL_SECS: u64 = 366 * 24 * 60 * 60;
const MAX_BYTES_PER_REQUEST: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    pub batch_wait_ms: u64,
    pub min_interval_ms: u64,
    pub max_authors_per_request: usize,
    pub authors_per_day: u32,
    pub authors_burst: u32,
    pub max_waiting: usize,
    pub max_waiting_secs: u64,
    pub max_remembered: usize,
    pub refresh_secs: u64,
    pub retry_missing_secs: u64,
    pub retry_failed_secs: u64,
    pub request_timeout_secs: u64,
    pub max_message_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            batch_wait_ms: 200,
            min_interval_ms: 1000,
            max_authors_per_request: 50,
            authors_per_day: 5000,
            authors_burst: 500,
            max_waiting: 1000,
            max_waiting_secs: 30,
            max_remembered: 100_000,
            refresh_secs: 6 * 60 * 60,
            retry_missing_secs: 60 * 60,
            retry_failed_secs: 30,
            request_timeout_secs: 8,
            max_message_bytes: 256 * 1024,
        }
    }
}

impl Limits {
    pub(super) fn validate(&self) -> Result<(), ConfigError> {
        check("batch_wait_ms", self.batch_wait_ms, 0..=10_000)?;
        check("min_interval_ms", self.min_interval_ms, 100..=3_600_000)?;
        let authors = self.max_authors_per_request;
        check("max_authors_per_request", authors, 1..=500)?;
        check("authors_per_day", self.authors_per_day, 1..=1_000_000)?;
        check("authors_burst", self.authors_burst, 1..=100_000)?;
        check("max_waiting", self.max_waiting, 1..=100_000)?;
        check("max_waiting_secs", self.max_waiting_secs, 1..=3600)?;
        check("max_remembered", self.max_remembered, authors..=1_000_000)?;
        for (name, secs) in [
            ("refresh_secs", self.refresh_secs),
            ("retry_missing_secs", self.retry_missing_secs),
            ("retry_failed_secs", self.retry_failed_secs),
        ] {
            check(name, secs, 1..=MAX_INTERVAL_SECS)?;
        }
        check("request_timeout_secs", self.request_timeout_secs, 1..=60)?;
        check(
            "max_message_bytes",
            self.max_message_bytes,
            1024..=1024 * 1024,
        )?;
        if self.batch_wait_ms >= self.max_waiting_secs.saturating_mul(1000) {
            return invalid("limits.batch_wait_ms must be shorter than limits.max_waiting_secs");
        }
        if authors.saturating_mul(self.max_message_bytes) > MAX_BYTES_PER_REQUEST {
            return invalid(format!(
                "limits.max_authors_per_request times limits.max_message_bytes must be at most {MAX_BYTES_PER_REQUEST}"
            ));
        }
        Ok(())
    }
}

fn check<T: PartialOrd + Display>(
    name: &str,
    value: T,
    allowed: RangeInclusive<T>,
) -> Result<(), ConfigError> {
    if allowed.contains(&value) {
        return Ok(());
    }
    let (least, most) = allowed.into_inner();
    invalid(format!("limits.{name} must be between {least} and {most}"))
}
