mod common;

use common::*;
use sabotenic_proto::Filter;
use sabotenic_subs::SubIndex;

fn measure(name: &str, filters: Vec<Filter>) {
    let mut index: SubIndex<(u32, u32)> = SubIndex::new();
    let empty = index.memory_usage();
    for (n, filter) in (0..).zip(&filters) {
        index.insert((n, 0), std::slice::from_ref(filter));
    }
    let used = index.memory_usage() - empty;
    let values: usize = filters.iter().map(values_in).sum();
    println!(
        "{name:<16} {:>8} {:>12.1} {:>12} {:>12.1} {:>10.1}",
        filters.len(),
        values as f64 / filters.len() as f64,
        used / filters.len(),
        used as f64 / values as f64,
        used as f64 / 1e6,
    );
}

fn main() {
    println!(
        "{:<16} {:>8} {:>12} {:>12} {:>12} {:>10}",
        "filters", "subs", "values/sub", "bytes/sub", "bytes/value", "total MB"
    );
    let mut rng = Rng::new(3);
    let mut many = |make: &mut dyn FnMut(&mut Rng) -> Filter| -> Vec<Filter> {
        (0..100_000).map(|_| make(&mut rng)).collect()
    };
    measure("#p x1", many(&mut mentions));
    measure("#e x1", many(&mut thread));
    measure("ids x1-5", many(&mut by_ids));
    measure("kinds", many(&mut global));
    measure("authors x1", many(&mut |rng| feed(rng, 1)));
    measure("authors x10", many(&mut |rng| feed(rng, 10)));
    measure("authors x100", many(&mut |rng| feed(rng, 100)));
    measure("#t x1", many(&mut |rng| short_tags(rng, 1)));
    measure("#t x20", many(&mut |rng| short_tags(rng, 20)));
    measure("#t x2000", {
        let mut rng = Rng::new(5);
        (0..320).map(|_| short_tags(&mut rng, 2000)).collect()
    });
    measure("mix", population(10_000));
    measure("mix", population(100_000));
}
