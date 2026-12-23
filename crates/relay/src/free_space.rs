use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use sabotenic_store::Space;
use tokio::time::Instant;

const PLENTY: u64 = u64::MAX;
const PERCENT_LEFT_WHEN_SCARCE: u64 = 20;
const PERCENT_LEFT_AT_EACH_WARNING: [u64; 4] = [PERCENT_LEFT_WHEN_SCARCE, 10, 5, 1];
const PERCENT_LEFT_WHEN_RECOVERED: u64 = 25;
const REPEAT_WARNING_EVERY: Duration = Duration::from_secs(6 * 60 * 60);

fn percent_left(space: Space) -> u64 {
    let left = u128::from(space.left_bytes()) * 100;
    let percent = left / u128::from(space.save_limit_bytes.max(1));
    u64::try_from(percent).unwrap_or(u64::MAX)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScarceSpace {
    pub left: u64,
    pub left_for_deletion_requests: u64,
}

#[derive(Debug)]
struct Shared {
    left: AtomicU64,
    left_for_deletion_requests: AtomicU64,
}

#[derive(Debug, Clone)]
pub struct FreeSpace(Arc<Shared>);

impl Default for FreeSpace {
    fn default() -> Self {
        Self(Arc::new(Shared {
            left: AtomicU64::new(PLENTY),
            left_for_deletion_requests: AtomicU64::new(PLENTY),
        }))
    }
}

impl FreeSpace {
    pub fn update(&self, space: Space) {
        let left = match percent_left(space) < PERCENT_LEFT_WHEN_SCARCE {
            true => space.left_bytes(),
            false => PLENTY,
        };
        self.0
            .left_for_deletion_requests
            .store(space.left_for_deletion_requests_bytes(), Ordering::Relaxed);
        self.0.left.store(left, Ordering::Release);
    }

    pub fn if_scarce(&self) -> Option<ScarceSpace> {
        let left = self.0.left.load(Ordering::Acquire);
        (left != PLENTY).then(|| ScarceSpace {
            left,
            left_for_deletion_requests: self.0.left_for_deletion_requests.load(Ordering::Relaxed),
        })
    }
}

#[derive(Debug, Default)]
pub struct SpaceWarnings {
    last: Option<Warning>,
}

#[derive(Debug, Clone, Copy)]
struct Warning {
    level: usize,
    at: Instant,
}

impl SpaceWarnings {
    pub fn report(&mut self, space: Space, now: Instant) {
        let percent = percent_left(space);
        if percent >= PERCENT_LEFT_WHEN_RECOVERED {
            self.last = None;
        }
        let level = PERCENT_LEFT_AT_EACH_WARNING
            .iter()
            .filter(|warned_below| percent < **warned_below)
            .count();
        let is_due = level > 0
            && self.last.is_none_or(|last| {
                level > last.level || now.saturating_duration_since(last.at) >= REPEAT_WARNING_EVERY
            });
        if is_due {
            self.last = Some(Warning { level, at: now });
            tracing::warn!(
                left_percent = percent,
                left_mib = space.left_bytes() / (1024 * 1024),
                "storage space is running low; limiting large events and the heaviest senders"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::lines_logged_by;

    const MIB: u64 = 1024 * 1024;

    fn space_left(left_mib: u64) -> Space {
        Space {
            used_bytes: (1000 - left_mib) * MIB,
            save_limit_bytes: 1000 * MIB,
            deletion_request_limit_bytes: 1032 * MIB,
        }
    }

    fn scarce(left_mib: u64) -> ScarceSpace {
        ScarceSpace {
            left: left_mib * MIB,
            left_for_deletion_requests: (left_mib + 32) * MIB,
        }
    }

    #[test]
    fn 残りが_2_割を下回っている間だけ_残量を返す() {
        let free_space = FreeSpace::default();
        assert_eq!(free_space.if_scarce(), None);
        for (left, expected) in [
            (1000, None),
            (200, None),
            (199, Some(scarce(199))),
            (0, Some(scarce(0))),
        ] {
            free_space.update(space_left(left));
            assert_eq!(free_space.if_scarce(), expected, "{left}");
        }
        free_space.update(space_left(500));
        assert_eq!(free_space.if_scarce(), None);
    }

    #[test]
    fn 使用量が上限を超えていても残量は_0_になる() {
        let free_space = FreeSpace::default();
        for save_limit_bytes in [0, 10 * MIB] {
            free_space.update(Space {
                used_bytes: 20 * MIB,
                save_limit_bytes,
                deletion_request_limit_bytes: save_limit_bytes,
            });
            let expected = ScarceSpace {
                left: 0,
                left_for_deletion_requests: 0,
            };
            assert_eq!(free_space.if_scarce(), Some(expected));
        }
    }

    #[test]
    fn 残量の警告は_段階が進んだときと_一定の間隔だけで出す() {
        let start = Instant::now();
        let mut warnings = SpaceWarnings::default();
        let lines = lines_logged_by(|| {
            for left in [1000, 200, 199, 198, 201, 199, 100, 99, 101, 99, 49, 9, 0, 9] {
                warnings.report(space_left(left), start);
            }
            let later = start + REPEAT_WARNING_EVERY;
            warnings.report(space_left(150), later - Duration::from_millis(1));
            warnings.report(space_left(150), later);
            warnings.report(space_left(150), later);
            warnings.report(space_left(250), later);
            warnings.report(space_left(190), later);
        });
        let left: Vec<&str> = lines
            .iter()
            .map(|line| line.rsplit(' ').next().unwrap())
            .collect();
        assert_eq!(
            left,
            [
                "left_mib=199",
                "left_mib=99",
                "left_mib=49",
                "left_mib=9",
                "left_mib=150",
                "left_mib=190"
            ],
            "{lines:?}"
        );
        assert!(lines[0].starts_with("WARN storage space is running low"));
    }
}
