use std::time::Duration;

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Debug)]
pub struct Allowance {
    interval: Duration,
    capacity: Duration,
    full_again_at: Duration,
}

impl Allowance {
    pub fn new(per_day: u32, burst: u32) -> Self {
        let interval = DAY
            .checked_div(per_day)
            .unwrap_or(DAY)
            .max(Duration::from_nanos(1));
        Self {
            interval,
            capacity: interval.saturating_mul(burst.max(1)),
            full_again_at: Duration::ZERO,
        }
    }

    pub fn available(&self, now: Duration) -> usize {
        let debt = self.full_again_at.saturating_sub(now);
        let credit = self.capacity.saturating_sub(debt);
        let count = credit
            .as_nanos()
            .checked_div(self.interval.as_nanos())
            .unwrap_or(0);
        usize::try_from(count).unwrap_or(usize::MAX)
    }

    pub fn available_at(&self) -> Duration {
        let usable_debt = self.capacity.saturating_sub(self.interval);
        self.full_again_at.saturating_sub(usable_debt)
    }

    pub fn take(&mut self, now: Duration, count: usize) {
        let count = u32::try_from(count).unwrap_or(u32::MAX);
        self.full_again_at = self
            .full_again_at
            .max(now)
            .saturating_add(self.interval.saturating_mul(count));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: Duration = Duration::from_secs(60 * 60);

    #[test]
    fn 最初はまとめて使え_使い切ると一定の間隔で_1_つずつ回復する() {
        let mut allowance = Allowance::new(24, 3);
        assert_eq!(allowance.available(Duration::ZERO), 3);
        allowance.take(Duration::ZERO, 3);
        assert_eq!(allowance.available(Duration::ZERO), 0);
        assert_eq!(allowance.available_at(), HOUR);
        assert_eq!(allowance.available(HOUR - Duration::from_nanos(1)), 0);
        assert_eq!(allowance.available(HOUR), 1);
        assert_eq!(allowance.available(HOUR * 2), 2);
    }

    #[test]
    fn 使わない時間が続いても_まとめて使える数より多くはならない() {
        let mut allowance = Allowance::new(24, 3);
        assert_eq!(allowance.available(HOUR * 1000), 3);
        allowance.take(HOUR * 1000, 2);
        assert_eq!(allowance.available(HOUR * 1000), 1);
        assert_eq!(allowance.available(HOUR * 5000), 3);
    }

    #[test]
    fn 極端な値でも_panic_しない() {
        for (per_day, burst) in [(0, 0), (1, u32::MAX), (u32::MAX, 1), (u32::MAX, u32::MAX)] {
            let mut allowance = Allowance::new(per_day, burst);
            for now in [Duration::ZERO, Duration::MAX] {
                allowance.take(now, usize::MAX);
                let _ = (allowance.available(now), allowance.available_at());
            }
        }
    }
}
