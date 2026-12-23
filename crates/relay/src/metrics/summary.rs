use std::time::Duration;

use super::histogram::HistogramTotal;
use super::labels::{EventOutcome, MemoryUse, MessageType};
use super::readings::Snapshot;

const MIB: u64 = 1024 * 1024;

pub fn log_summary(earlier: &Snapshot, now: &Snapshot, elapsed: Duration) {
    let recent = now.totals.since(&earlier.totals);
    let sum = |counts: &[u64]| -> u64 { counts.iter().sum() };
    let events = |outcome: EventOutcome| recent.events.get(outcome as usize).copied();
    let events_if_any = |outcome| events(outcome).filter(|count| *count > 0);
    let messages = |message: MessageType| recent.messages.get(message as usize).copied();
    let milliseconds = |of: &HistogramTotal, percent| {
        let at_most = of.percentile(percent);
        at_most.map(tracing::field::display)
    };
    let memory_mib = |of: MemoryUse| {
        let gauge = now.memory.iter().find(|gauge| gauge.of == of);
        gauge.map(|gauge| gauge.used as u64 / MIB)
    };
    let database = now.database.as_ref();
    tracing::info!(
        secs = elapsed.as_secs(),
        connections = now.totals.open_connections(),
        opened = sum(&recent.connections_opened),
        closed = sum(&recent.connections_closed),
        refused = sum(&recent.connections_refused),
        events = messages(MessageType::Event),
        stored = events(EventOutcome::Stored),
        replaced = events(EventOutcome::Replaced),
        duplicate = events(EventOutcome::Duplicate),
        broadcast = events(EventOutcome::Broadcast),
        refused_events = events(EventOutcome::Refused),
        failed = events(EventOutcome::Failed),
        joined = events_if_any(EventOutcome::Joined),
        left = events_if_any(EventOutcome::Left),
        deliveries = sum(&recent.deliveries),
        sent_mib = sum(&recent.sent_bytes) / MIB,
        subscriptions = now.totals.open_subscriptions(),
        reqs = messages(MessageType::Req),
        closed_requests = sum(&recent.closed_requests),
        ok_ms_p50 = milliseconds(&recent.event_to_ok, 50),
        ok_ms_p99 = milliseconds(&recent.event_to_ok, 99),
        eose_ms_p50 = milliseconds(&recent.req_to_eose, 50),
        eose_ms_p99 = milliseconds(&recent.req_to_eose, 99),
        commit_ms_p99 = milliseconds(&recent.commit, 99),
        write_queue = now.totals.writes_in_queue(),
        query_queue = now.queries_waiting,
        send_mib = memory_mib(MemoryUse::Send),
        subscription_mib = memory_mib(MemoryUse::SubscriptionsAndQueries),
        database_events = database.map(|stats| stats.events),
        database_used_percent = database.and_then(|stats| {
            stats
                .used_bytes
                .saturating_mul(100)
                .checked_div(stats.save_limit_bytes)
        }),
        "relay status"
    );
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use sabotenic_store::Stats;

    use super::*;
    use crate::metrics::counter::{ThreadCounts, Totals};
    use crate::metrics::readings::MemoryGauge;
    use crate::test_support::{lines_logged_by, temporary_store};

    fn snapshot(thread: &Arc<ThreadCounts>, database: Option<Stats>) -> Snapshot {
        let gauge = |of, used| MemoryGauge {
            of,
            used,
            limit: 256 << 20,
        };
        Snapshot {
            totals: Totals::of([thread]),
            memory: [
                gauge(MemoryUse::Send, 3 << 20),
                gauge(MemoryUse::SubscriptionsAndQueries, 5 << 20),
                gauge(MemoryUse::WriteQueue, 0),
                gauge(MemoryUse::Syncs, 0),
            ],
            queries_waiting: 2,
            database,
        }
    }

    #[test]
    fn 前回からの増えた分と_今の値を_1_行にまとめる() {
        let (store, _dir) = temporary_store(16 << 20);
        let stats = Stats {
            events: 42,
            used_bytes: 25,
            save_limit_bytes: 100,
            ..store.stats().unwrap()
        };
        let thread = Arc::new(ThreadCounts::default());
        thread.connections_opened.add(0, 10);
        thread.connections_closed.add(0, 4);
        thread.commit.observe(Duration::from_secs(9));
        let earlier = snapshot(&thread, None);
        thread.connections_opened.add(0, 1);
        thread.events.add(EventOutcome::Stored as usize, 7);
        thread.events.add(EventOutcome::Joined as usize, 1);
        thread.messages.add(MessageType::Event as usize, 8);
        thread.sent_bytes.add(0, 9 << 20);
        for millis in [1, 1, 40] {
            thread.event_to_ok.observe(Duration::from_millis(millis));
        }
        thread.commit.observe(Duration::from_secs(20));
        let now = snapshot(&thread, Some(stats));

        let elapsed = Duration::from_secs(600);
        let lines = lines_logged_by(|| log_summary(&earlier, &now, elapsed));
        assert_eq!(
            lines,
            [
                "INFO relay status secs=600 connections=7 opened=1 closed=0 refused=0 \
                 events=8 stored=7 replaced=0 duplicate=0 broadcast=0 refused_events=0 failed=0 \
                 joined=1 deliveries=0 sent_mib=9 subscriptions=0 reqs=0 closed_requests=0 \
                 ok_ms_p50=1 ok_ms_p99=50 commit_ms_p99=inf write_queue=0 query_queue=2 \
                 send_mib=3 subscription_mib=5 database_events=42 database_used_percent=25"
            ]
        );
    }
}
