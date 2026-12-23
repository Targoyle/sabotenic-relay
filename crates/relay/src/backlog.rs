use std::time::Duration;

use tokio::time::Instant;

pub const HOPELESS_MULTIPLE: usize = 4;

#[derive(Debug)]
pub struct BacklogWatch {
    limit: usize,
    grace: Duration,
    over_since: Option<Instant>,
}

impl BacklogWatch {
    pub fn new(limit: usize, grace: Duration) -> Self {
        Self {
            limit,
            grace,
            over_since: None,
        }
    }

    pub fn is_hopeless(&mut self, bytes_left_after_writing: usize, now: Instant) -> bool {
        if bytes_left_after_writing <= self.limit {
            self.over_since = None;
            return false;
        }
        let since = *self.over_since.get_or_insert(now);
        bytes_left_after_writing > self.limit.saturating_mul(HOPELESS_MULTIPLE)
            || now >= since + self.grace
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.over_since.map(|since| since + self.grace)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRACE: Duration = Duration::from_secs(5);

    #[test]
    fn 上限超過が猶予期間続いたら切断対象にする() {
        let start = Instant::now();
        let mut watch = BacklogWatch::new(100, GRACE);
        assert!(!watch.is_hopeless(100, start));
        assert_eq!(watch.deadline(), None);
        assert!(!watch.is_hopeless(101, start));
        assert_eq!(watch.deadline(), Some(start + GRACE));
        assert!(!watch.is_hopeless(400, start + GRACE - Duration::from_millis(1)));
        assert!(watch.is_hopeless(101, start + GRACE));
    }

    #[test]
    fn 一度でも上限以下になれば猶予期間をリセットする() {
        let start = Instant::now();
        let mut watch = BacklogWatch::new(100, GRACE);
        assert!(!watch.is_hopeless(200, start));
        assert!(!watch.is_hopeless(100, start + GRACE));
        assert_eq!(watch.deadline(), None);
        assert!(!watch.is_hopeless(200, start + GRACE * 2));
        assert!(!watch.is_hopeless(200, start + GRACE * 2 + GRACE / 2));
        assert!(watch.is_hopeless(200, start + GRACE * 3));
    }

    #[test]
    fn 上限の既定倍率を超過したら猶予を待たずに切断対象にする() {
        let mut watch = BacklogWatch::new(100, GRACE);
        let now = Instant::now();
        assert!(!watch.is_hopeless(100 * HOPELESS_MULTIPLE, now));
        assert!(watch.is_hopeless(100 * HOPELESS_MULTIPLE + 1, now));
    }
}
