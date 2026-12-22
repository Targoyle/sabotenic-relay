mod common;

use std::ops::ControlFlow;

use common::{NOW, event, options, temp_dir};
use sabotenic_proto::{EventView, Filter};
use sabotenic_store::{Count, Progress, Query, Store};

#[test]
fn readme_の例のとおりに使える() -> Result<(), sabotenic_store::StoreError> {
    let dir = temp_dir();
    let store = Store::open(dir.path(), &options())?;

    let writer = store.clone();
    let events = [event(1, 1, 1, 100, &[]), event(2, 1, 1, 101, &[])];
    let batch: Vec<_> = events.iter().map(|ev| (ev, &b"{}"[..])).collect();
    let outcomes = writer.write_batch(batch, NOW)?;
    assert!(outcomes.iter().all(|outcome| outcome.should_broadcast()));
    while writer.sweep_expired(NOW, 500)? == 500 {}

    let mut query = Query::new(vec![Filter::default()], NOW);
    let mut out = Vec::new();
    let mut last_seen = None;
    while store.query_step(&mut query, 1_000, |rec| {
        out.extend_from_slice(rec.json());
        last_seen = Some(*rec.id());
        ControlFlow::Continue(())
    })? == Progress::More
    {}
    assert_eq!(out, b"{}{}");
    assert_eq!(last_seen, Some([1; 32]));

    let mut count = Count::new(vec![Filter::default()], NOW);
    while store.count_step(&mut count, 1_000)? == Progress::More {}
    assert_eq!(count.total(), 2);
    Ok(())
}
