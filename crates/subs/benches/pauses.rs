mod common;

use std::time::{Duration, Instant};

use common::*;
use sabotenic_proto::{Event, Filter};
use sabotenic_subs::SubIndex;

const ROUNDS: usize = 5;
const KEPT_ONE_IN: usize = 20;
const VALUES_PER_CONNECTION: usize = 20_000;
const MATCHES_BETWEEN_CLOSINGS: usize = 20;
const STEPS_PER_SLICE: usize = 500;
const MOST_SLICES_UNDER_CHURN: usize = 2_000;
const CHURNED_SUBS: usize = 16;
const VALUES_PER_CHURNED_SUB: u64 = 200;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tidying {
    LeftToOtherCalls,
    InSlices,
    LeftToCaller,
}

impl Tidying {
    fn mark(self) -> &'static str {
        match self {
            Self::LeftToOtherCalls => "",
            Self::InSlices => "tidy",
            Self::LeftToCaller => "none",
        }
    }

    fn new_index(self) -> SubIndex<usize> {
        match self {
            Self::LeftToOtherCalls | Self::InSlices => SubIndex::new(),
            Self::LeftToCaller => SubIndex::tidied_by_caller(),
        }
    }
}

#[derive(Default)]
struct Longest {
    calls: Vec<Duration>,
    next: usize,
}

impl Longest {
    fn start_round(&mut self) {
        self.next = 0;
    }

    fn record(&mut self, work: impl FnOnce()) {
        let start = Instant::now();
        work();
        let took = start.elapsed();
        match self.calls.get_mut(self.next) {
            Some(fastest) => *fastest = took.min(*fastest),
            None => self.calls.push(took),
        }
        self.next += 1;
    }

    fn micros(&self) -> f64 {
        self.calls
            .iter()
            .max()
            .map_or(0.0, |d| d.as_secs_f64() * 1e6)
    }

    fn nanos_per(&self, values: usize) -> f64 {
        self.calls.iter().sum::<Duration>().as_secs_f64() * 1e9 / values as f64
    }
}

fn shuffled(len: usize) -> Vec<usize> {
    let mut order: Vec<usize> = (0..len).collect();
    let mut rng = Rng::new(17);
    for left in (1..len).rev() {
        order.swap(left, rng.below(left as u64 + 1) as usize);
    }
    order
}

fn tidy_up(index: &mut SubIndex<usize>, tidying: &mut Longest) {
    let mut is_left = true;
    while is_left {
        tidying.record(|| is_left = index.tidy(STEPS_PER_SLICE));
    }
}

fn measure(name: &str, subs: &[Filter], tidying: Tidying) {
    let values: usize = subs.iter().map(values_in).sum();
    let mut removal_order = shuffled(subs.len());
    removal_order.truncate(subs.len() - subs.len() / KEPT_ONE_IN);
    let removed_values = removal_order.iter().map(|&key| values_in(&subs[key])).sum();
    let unwanted = event(bytes32(9, 1), 1111, &[("e", bytes32(9, 2))]);

    let [mut inserting, mut removing, mut matching, mut tidied] =
        std::array::from_fn(|_| Longest::default());
    let (mut peak, mut left_over) = (0, 0);
    let mut out = Vec::new();
    for _ in 0..ROUNDS {
        let mut index = SubIndex::new();
        [&mut inserting, &mut removing, &mut matching, &mut tidied]
            .into_iter()
            .for_each(Longest::start_round);
        for (key, filter) in subs.iter().enumerate() {
            inserting.record(|| {
                index.insert(key, std::slice::from_ref(filter));
            });
        }
        peak = index.memory_usage();
        for key in &removal_order {
            removing.record(|| {
                index.remove(key);
            });
            matching.record(|| index.find_matches(&unwanted, &mut out));
            if tidying == Tidying::InSlices {
                tidy_up(&mut index, &mut tidied);
            }
        }
        left_over = index.memory_usage();
    }
    println!(
        "{name:<18} {:<5} {:>9} {:>9} {:>11.1} {:>9.0} {:>11.1} {:>9.0} {:>10.1} {:>9.1} {:>9.0} {:>8.1} {:>8.1}",
        tidying.mark(),
        subs.len(),
        values,
        inserting.micros(),
        inserting.nanos_per(values),
        removing.micros(),
        removing.nanos_per(removed_values),
        matching.micros(),
        tidied.micros(),
        tidied.nanos_per(removed_values),
        peak as f64 / 1e6,
        left_over as f64 / 1e6,
    );
}

fn measure_closing(name: &str, subs: &[Filter], note: &Event, tidying: Tidying) {
    let per_connection = VALUES_PER_CONNECTION / values_in(&subs[0]).max(1);
    let connections: Vec<Vec<usize>> = shuffled(subs.len())
        .chunks(per_connection)
        .map(<[usize]>::to_vec)
        .collect();
    let closed = connections.len() - connections.len() / KEPT_ONE_IN;
    let [mut closing, mut matching, mut tidied] = std::array::from_fn(|_| Longest::default());
    let mut out = Vec::new();
    for _ in 0..ROUNDS {
        let mut index = tidying.new_index();
        [&mut closing, &mut matching, &mut tidied]
            .into_iter()
            .for_each(Longest::start_round);
        for (key, filter) in subs.iter().enumerate() {
            index.insert(key, std::slice::from_ref(filter));
        }
        for connection in &connections[..closed] {
            closing.record(|| {
                for key in connection {
                    index.remove(key);
                }
            });
            for _ in 0..MATCHES_BETWEEN_CLOSINGS {
                out.clear();
                matching.record(|| index.find_matches(note, &mut out));
            }
            if tidying == Tidying::InSlices {
                tidy_up(&mut index, &mut tidied);
            }
        }
    }
    println!(
        "{name:<18} {:<5} {:>9} {:>9} {:>11.1} {:>11.1} {:>11.1}",
        tidying.mark(),
        connections.len(),
        per_connection,
        closing.micros(),
        matching.micros(),
        tidied.micros(),
    );
}

fn measure_slices(
    name: &str,
    before: &[Filter],
    removed: usize,
    first_added_key: usize,
    added: &[Filter],
) {
    let (mut inserting, mut slices) = (Longest::default(), 0);
    let values: usize = added.iter().map(values_in).sum();
    for _ in 0..ROUNDS {
        let mut index = SubIndex::new();
        inserting.start_round();
        for (key, filter) in before.iter().enumerate() {
            index.insert(key, std::slice::from_ref(filter));
        }
        for key in 0..removed {
            index.remove(&key);
        }
        for (key, filter) in (first_added_key..).zip(added) {
            let mut inserted = None;
            while inserted.is_none() {
                inserting.record(|| {
                    inserted =
                        index.insert_some(key, std::slice::from_ref(filter), STEPS_PER_SLICE);
                });
            }
        }
        slices = inserting.next;
    }
    println!(
        "{name:<18} {:>9} {:>9} {:>9} {:>11.1} {:>9.0}",
        added.len(),
        values,
        slices,
        inserting.micros(),
        inserting.nanos_per(values),
    );
}

fn measure_slices_under_churn(name: &str, added: &Filter) {
    let (mut inserting, mut slices, mut is_finished) = (Longest::default(), 0, true);
    let churned: Vec<Filter> = (0..CHURNED_SUBS as u64)
        .map(|n| 1_000_000 + n * VALUES_PER_CHURNED_SUB)
        .map(|first| Filter {
            tags: vec![numbered_tag(first..first + VALUES_PER_CHURNED_SUB)],
            ..Default::default()
        })
        .collect();
    for _ in 0..ROUNDS {
        let mut index = SubIndex::new();
        inserting.start_round();
        let mut inserted = None;
        while inserted.is_none() && inserting.next < MOST_SLICES_UNDER_CHURN {
            inserting.record(|| {
                inserted = index.insert_some(0, std::slice::from_ref(added), STEPS_PER_SLICE);
            });
            for (key, filter) in (1..).zip(&churned) {
                index.insert(key, std::slice::from_ref(filter));
            }
            for key in 1..=churned.len() {
                index.remove(&key);
            }
        }
        slices = inserting.next;
        is_finished &= inserted.is_some();
    }
    println!(
        "{name:<18} {:>9} {:>9} {:>9} {:>11.1} {:>9}",
        1,
        values_in(added),
        slices,
        inserting.micros(),
        if is_finished { "finished" } else { "gave up" },
    );
}

fn main() {
    let wanted: Vec<String> = (std::env::args().skip(1))
        .filter(|arg| !arg.starts_with("--"))
        .collect();
    let is_wanted =
        |name: &str| wanted.is_empty() || wanted.iter().any(|part| name.contains(part.as_str()));

    println!(
        "{:<18} {:<5} {:>9} {:>9} {:>11} {:>9} {:>11} {:>9} {:>10} {:>9} {:>9} {:>8} {:>8}",
        "filters",
        "",
        "subs",
        "values",
        "insert max",
        "ns/value",
        "remove max",
        "ns/value",
        "match max",
        "tidy max",
        "ns/value",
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
    let same_kind = |subs: usize| -> Vec<Filter> {
        vec![
            Filter {
                kinds: Some(vec![1]),
                ..Default::default()
            };
            subs
        ]
    };
    let mut rng = Rng::new(3);
    let mut feeds =
        |subs: usize, len: u64| -> Vec<Filter> { (0..subs).map(|_| feed(&mut rng, len)).collect() };
    let both = [Tidying::LeftToOtherCalls, Tidying::InSlices];
    for (name, subs) in [
        ("distinct x1", distinct(300_000, 1)),
        ("distinct x1 L", distinct(2_000_000, 1)),
        ("distinct x100", distinct(4_000, 100)),
        ("distinct x1000", distinct(400, 1_000)),
        ("distinct x5000", distinct(80, 5_000)),
        ("distinct x20000", distinct(20, 20_000)),
        ("distinct x1000 L", distinct(1_600, 1_000)),
        ("distinct x1000 XL", distinct(4_000, 1_000)),
        ("same kind x1", same_kind(1_000_000)),
        ("authors x1000", feeds(400, 1_000)),
        ("mix", population(10_000)),
    ] {
        if is_wanted(name) {
            for tidying in both {
                measure(name, &subs, tidying);
            }
        }
    }

    println!();
    println!(
        "{:<18} {:<5} {:>9} {:>9} {:>11} {:>11} {:>11}",
        "closing", "", "conns", "subs/conn", "close max", "match max", "tidy max"
    );
    let note = event(author(1), 1, &[]);
    for (name, subs) in [
        ("distinct x100", distinct(4_000, 100)),
        ("distinct x1000", distinct(1_600, 1_000)),
        ("distinct x5000", distinct(320, 5_000)),
        ("authors x1000", feeds(400, 1_000)),
    ] {
        if is_wanted(name) {
            for tidying in both.into_iter().chain([Tidying::LeftToCaller]) {
                measure_closing(name, &subs, &note, tidying);
            }
        }
    }

    println!();
    println!(
        "{:<18} {:>9} {:>9} {:>9} {:>11} {:>9}",
        "insert in slices", "subs", "values", "slices", "slice max", "ns/value"
    );
    for values in [1_000, 5_000, 20_000] {
        if !is_wanted(&format!("distinct x{values}")) {
            continue;
        }
        let mut subs = distinct(1_600_000 / values + 20, values);
        let added = subs.split_off(subs.len() - 20);
        for (note, removed) in [("", 0), (" B", subs.len() - subs.len() / KEPT_ONE_IN)] {
            let name = format!("distinct x{values}{note}");
            measure_slices(&name, &subs, removed, subs.len(), &added);
        }
        let name = format!("distinct x{values} R");
        let single_valued = distinct(subs.len() as u64, 1);
        measure_slices(&name, &subs, 0, 0, &single_valued);
    }

    println!();
    println!(
        "{:<18} {:>9} {:>9} {:>9} {:>11} {:>9}",
        "slices under churn", "subs", "values", "slices", "slice max", ""
    );
    for values in [1_000, 5_000, 20_000] {
        let name = format!("distinct x{values}");
        if is_wanted(&name) {
            measure_slices_under_churn(&name, &distinct(1, values)[0]);
        }
    }
}
