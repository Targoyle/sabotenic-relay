use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::hash::Hash;
use std::time::Duration;

use tokio::time::Instant;

pub const REPORT_SAME_EVENT_EVERY: Duration = Duration::from_secs(60);

#[derive(Debug)]
pub struct RepeatedReports<K> {
    last_report: HashMap<K, LastReport>,
}

#[derive(Debug)]
struct LastReport {
    at: Instant,
    unreported: u64,
}

impl<K> Default for RepeatedReports<K> {
    fn default() -> Self {
        Self {
            last_report: HashMap::new(),
        }
    }
}

impl<K: Eq + Hash> RepeatedReports<K> {
    pub fn due(&mut self, event: K, now: Instant) -> Option<u64> {
        match self.last_report.entry(event) {
            Entry::Vacant(first) => {
                first.insert(LastReport {
                    at: now,
                    unreported: 0,
                });
                Some(0)
            }
            Entry::Occupied(mut known) => {
                let report = known.get_mut();
                if now.duration_since(report.at) < REPORT_SAME_EVENT_EVERY {
                    report.unreported = report.unreported.saturating_add(1);
                    return None;
                }
                report.at = now;
                Some(std::mem::take(&mut report.unreported))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 同じ失敗が続く間は_決めた間隔で_省いた数と一緒に報告する() {
        const TOO_MANY_OPEN_FILES: Option<i32> = Some(24);
        const OUT_OF_MEMORY: Option<i32> = Some(12);
        const BETWEEN_FAILURES: Duration = Duration::from_millis(100);
        let mut failures = RepeatedReports::default();
        let start = Instant::now();
        assert_eq!(failures.due(TOO_MANY_OPEN_FILES, start), Some(0));
        for i in 1..600 {
            let now = start + BETWEEN_FAILURES * i;
            assert_eq!(failures.due(TOO_MANY_OPEN_FILES, now), None, "{i}");
        }
        assert_eq!(failures.due(OUT_OF_MEMORY, start), Some(0));
        let later = start + REPORT_SAME_EVENT_EVERY;
        assert_eq!(failures.due(TOO_MANY_OPEN_FILES, later), Some(599));
        assert_eq!(failures.due(TOO_MANY_OPEN_FILES, later), None);
        assert_eq!(failures.due(OUT_OF_MEMORY, later), Some(0));
    }
}
