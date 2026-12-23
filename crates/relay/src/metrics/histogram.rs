use std::fmt::{self, Display, Formatter};
use std::time::Duration;

use super::counter::{Cells, since};

const NANOS_PER_MICRO: u64 = 1_000;
const MICROS_PER_MILLI: f64 = 1_000.0;
const NANOS_PER_SEC: f64 = 1_000_000_000.0;
const MICROS_PER_SEC: f64 = 1_000_000.0;

pub const BOUNDS_MICROS: [u64; 16] = [
    100, 250, 500, 1_000, 2_500, 5_000, 10_000, 25_000, 50_000, 100_000, 250_000, 500_000,
    1_000_000, 2_500_000, 5_000_000, 10_000_000,
];
const BUCKETS: usize = BOUNDS_MICROS.len() + 1;

#[derive(Debug, Default)]
pub struct Histogram {
    buckets: Cells<BUCKETS>,
    sum_nanos: Cells<1>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HistogramTotal {
    buckets: [u64; BUCKETS],
    sum_nanos: [u64; 1],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AtMost {
    Micros(u64),
    AboveEveryBound,
}

pub fn whole_nanos(elapsed: Duration) -> u64 {
    u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX)
}

pub fn seconds(nanos: u64) -> f64 {
    nanos as f64 / NANOS_PER_SEC
}

fn bucket_of(nanos: u64) -> usize {
    BOUNDS_MICROS.partition_point(|bound| bound * NANOS_PER_MICRO < nanos)
}

impl Histogram {
    pub fn observe(&self, elapsed: Duration) {
        let nanos = whole_nanos(elapsed);
        self.buckets.add(bucket_of(nanos), 1);
        self.sum_nanos.add(0, nanos);
    }

    pub fn add_to(&self, total: &mut HistogramTotal) {
        self.buckets.add_to(&mut total.buckets);
        self.sum_nanos.add_to(&mut total.sum_nanos);
    }
}

impl HistogramTotal {
    pub fn since(&self, earlier: &Self) -> Self {
        Self {
            buckets: since(&self.buckets, &earlier.buckets),
            sum_nanos: since(&self.sum_nanos, &earlier.sum_nanos),
        }
    }

    pub fn count(&self) -> u64 {
        self.buckets.iter().sum()
    }

    pub fn sum_seconds(&self) -> f64 {
        let [nanos] = self.sum_nanos;
        seconds(nanos)
    }

    pub fn cumulative(&self) -> impl Iterator<Item = (Option<f64>, u64)> {
        let bounds = BOUNDS_MICROS
            .iter()
            .map(|micros| Some(*micros as f64 / MICROS_PER_SEC))
            .chain([None]);
        let mut so_far = 0;
        let counts = self.buckets.iter().map(move |count| {
            so_far += count;
            so_far
        });
        bounds.zip(counts)
    }

    pub fn percentile(&self, percent: u64) -> Option<AtMost> {
        let rank = self.count().saturating_mul(percent).div_ceil(100).max(1);
        let mut so_far = 0;
        let bucket = self.buckets.iter().position(|count| {
            so_far += count;
            so_far >= rank
        })?;
        Some(match BOUNDS_MICROS.get(bucket) {
            Some(micros) => AtMost::Micros(*micros),
            None => AtMost::AboveEveryBound,
        })
    }
}

impl Display for AtMost {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Micros(micros) => write!(f, "{}", *micros as f64 / MICROS_PER_MILLI),
            Self::AboveEveryBound => f.write_str("inf"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn total_of(elapsed: &[Duration]) -> HistogramTotal {
        let histogram = Histogram::default();
        for elapsed in elapsed {
            histogram.observe(*elapsed);
        }
        let mut total = HistogramTotal::default();
        histogram.add_to(&mut total);
        total
    }

    #[test]
    fn 境界の値は_その境界の区間に入り_少しでも超えたら次の区間に入る() {
        for (index, micros) in BOUNDS_MICROS.iter().enumerate() {
            let nanos = micros * 1_000;
            assert_eq!(bucket_of(nanos), index);
            assert_eq!(bucket_of(nanos + 1), index + 1);
        }
        assert_eq!(bucket_of(0), 0);
        assert_eq!(bucket_of(u64::MAX), BOUNDS_MICROS.len());
    }

    #[test]
    fn 累積の数は増える一方で_最後が全体の数になる() {
        let total = total_of(&[
            Duration::from_micros(80),
            Duration::from_millis(1),
            Duration::from_millis(3),
            Duration::from_secs(60),
        ]);
        let cumulative: Vec<_> = total.cumulative().collect();
        assert_eq!(cumulative.first(), Some(&(Some(0.0001), 1)));
        assert_eq!(cumulative.get(3), Some(&(Some(0.001), 2)));
        assert_eq!(cumulative.get(5), Some(&(Some(0.005), 3)));
        assert_eq!(cumulative.get(15), Some(&(Some(10.0), 3)));
        assert_eq!(cumulative.last(), Some(&(None, 4)));
        assert!(cumulative.is_sorted_by_key(|(_, count)| *count));
        assert_eq!(total.count(), 4);
        assert!((total.sum_seconds() - 60.004_08).abs() < 1e-9);
    }

    #[test]
    fn 百分位は_その順位の値が入った区間の上の境界になる() {
        let percentiles = |total: &HistogramTotal| {
            [50, 99].map(|percent| total.percentile(percent).map(|at_most| at_most.to_string()))
        };
        assert_eq!(percentiles(&total_of(&[])), [None, None]);

        let mut observed = vec![Duration::from_micros(200); 98];
        observed.extend([Duration::from_millis(20); 2]);
        let total = total_of(&observed);
        let texts = percentiles(&total).map(Option::unwrap);
        assert_eq!(texts, ["0.25", "25"]);

        observed.extend([Duration::from_secs(11); 2]);
        assert_eq!(percentiles(&total_of(&observed))[1].as_deref(), Some("inf"));
    }

    #[test]
    fn 前回からの差だけで百分位を求められる() {
        let earlier = total_of(&[Duration::from_secs(5); 100]);
        let mut now = earlier.clone();
        let recent = Histogram::default();
        recent.observe(Duration::from_millis(1));
        recent.add_to(&mut now);
        let difference = now.since(&earlier);
        assert_eq!(difference.count(), 1);
        assert_eq!(difference.percentile(99), Some(AtMost::Micros(1_000)));
    }
}
