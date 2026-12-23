mod common;

use std::ops::ControlFlow;

use common::{NOW, event, options, temp_dir};
use sabotenic_proto::{EventView, Filter};
use sabotenic_store::{Count, Progress, Query, Store};

const WRITE_BUDGET: usize = 4_096;
const QUERY_BUDGET: usize = 512;
const MAX_REPLY_BYTES: usize = 64 * 1024;

#[test]
fn readme_の使用例どおりに動作する() -> Result<(), sabotenic_store::StoreError> {
    let dir = temp_dir();
    let store = Store::open(dir.path(), &options())?;

    let writer = store.clone();
    let events = [event(1, 1, 1, 100, &[]), event(2, 1, 1, 101, &[])];
    let mut waiting: Vec<_> = events.iter().map(|ev| (ev, vec![b'x'; 60_000])).collect();
    let mut replies = Vec::new();
    while !waiting.is_empty() {
        let items = waiting.iter().map(|(ev, json)| (*ev, json.as_slice()));
        let (done, has_backlog) = match writer.write_batch(items, NOW, WRITE_BUDGET) {
            Ok(written) => {
                let done = written.outcomes.into_iter().map(Ok).collect();
                (done, written.cleaned.has_backlog)
            }
            Err(error) => (vec![Err(error)], false),
        };
        for ((ev, _), outcome) in waiting.drain(..done.len()).zip(done) {
            replies.push((ev.id, outcome?));
        }
        if has_backlog {
            writer.clean_up(NOW, WRITE_BUDGET)?;
        }
    }
    assert!(
        replies
            .iter()
            .all(|(_, outcome)| outcome.should_broadcast())
    );
    assert_eq!(replies.len(), 2);

    let mut query = Query::new(vec![Filter::default()], NOW);
    let mut sizes = Vec::new();
    let mut last_seen = None;
    loop {
        let mut out = Vec::new();
        let progress = store.query_step(&mut query, QUERY_BUDGET, |rec| {
            out.extend_from_slice(rec.json());
            last_seen = Some(*rec.id());
            if out.len() < MAX_REPLY_BYTES {
                ControlFlow::Continue(())
            } else {
                ControlFlow::Break(())
            }
        })?;
        sizes.push(out.len());
        if progress == Progress::Done {
            break;
        }
    }
    assert_eq!(sizes, [120_000, 0]);
    assert_eq!(last_seen, Some([1; 32]));

    let mut count = Count::new(vec![Filter::default()], NOW);
    while store.count_step(&mut count, QUERY_BUDGET)? == Progress::More {}
    assert_eq!(count.total(), 2);
    Ok(())
}
