mod common;

use std::time::{Duration, Instant};

use common::*;
use sabotenic_proto::Filter;
use sabotenic_subs::SubIndex;

const ROUNDS: usize = 5;
const KEPT_ONE_IN: usize = 20;

struct Longest {
    calls: Vec<Duration>,
}

impl Longest {
    fn new() -> Self {
        Self { calls: Vec::new() }
    }

    fn record(&mut self, call: usize, work: impl FnOnce()) {
        let start = Instant::now();
        work();
        let took = start.elapsed();
        match self.calls.get_mut(call) {
            Some(fastest) => *fastest = took.min(*fastest),
            None => self.calls.push(took),
        }
    }

    fn micros(&self) -> f64 {
        self.calls
            .iter()
            .max()
            .map_or(0.0, |d| d.as_secs_f64() * 1e6)
    }

    fn total_millis(&self) -> f64 {
        self.calls.iter().sum::<Duration>().as_secs_f64() * 1e3
    }
}

fn measure(name: &str, subs: Vec<Filter>) {
    let mut removal_order: Vec<usize> = (0..subs.len()).collect();
    let mut rng = Rng::new(17);
    for left in (1..removal_order.len()).rev() {
        removal_order.swap(left, rng.below(left as u64 + 1) as usize);
    }
    removal_order.truncate(subs.len() - subs.len() / KEPT_ONE_IN);

    let (mut inserting, mut removing) = (Longest::new(), Longest::new());
    let (mut peak, mut left_over) = (0, 0);
    for _ in 0..ROUNDS {
        let mut index = SubIndex::new();
        for (key, filter) in subs.iter().enumerate() {
            inserting.record(key, || {
                index.insert(key, std::slice::from_ref(filter));
            });
        }
        peak = index.memory_usage();
        for (call, key) in removal_order.iter().enumerate() {
            removing.record(call, || {
                index.remove(key);
            });
        }
        left_over = index.memory_usage();
    }
    println!(
        "{name:<18} {:>8} {:>9} {:>11.1} {:>11.1} {:>11.1} {:>11.1} {:>9.1} {:>9.1}",
        subs.len(),
        subs.iter().map(values_in).sum::<usize>(),
        inserting.micros(),
        inserting.total_millis(),
        removing.micros(),
        removing.total_millis(),
        peak as f64 / 1e6,
        left_over as f64 / 1e6,
    );
}

fn main() {
    println!(
        "{:<18} {:>8} {:>9} {:>11} {:>11} {:>11} {:>11} {:>9} {:>9}",
        "filters",
        "subs",
        "values",
        "insert max",
        "total ms",
        "remove max",
        "total ms",
        "peak MB",
        "left MB"
    );
    let distinct = |subs: u64, values: u64| -> Vec<Filter> {
        (0..subs)
            .map(|n| Filter {
                tags: vec![numbered_tag(n * values..(n + 1) * values)],
                ..Default::default()
            })
            .collect()
    };
    measure("distinct x1", distinct(300_000, 1));
    measure("distinct x100", distinct(4_000, 100));
    measure("distinct x1000", distinct(400, 1_000));
    measure("distinct x20000", distinct(20, 20_000));
    measure("distinct x1000 L", distinct(1_600, 1_000));
    let mut rng = Rng::new(3);
    measure(
        "authors x1000",
        (0..400).map(|_| feed(&mut rng, 1_000)).collect(),
    );
    measure("mix", population(10_000));
}
