use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::histogram::{Histogram, HistogramTotal};
use super::labels::{
    AuthenticationFailure, ClosedReason, ConnectionEnd, ConnectionRefusal, EventOutcome,
    HttpStatus, ManagementResult, MessageType, ProfileNotice, RefusalReason, SyncRefusalReason,
    WriteQueueShare,
};

#[derive(Debug)]
pub struct Cells<const N: usize>([AtomicU64; N]);

impl<const N: usize> Default for Cells<N> {
    fn default() -> Self {
        Self([const { AtomicU64::new(0) }; N])
    }
}

impl<const N: usize> Cells<N> {
    pub fn add(&self, index: usize, amount: u64) {
        if let Some(cell) = self.0.get(index) {
            let before = cell.load(Ordering::Relaxed);
            cell.store(before.wrapping_add(amount), Ordering::Relaxed);
        }
    }

    pub fn set(&self, index: usize, value: u64) {
        if let Some(cell) = self.0.get(index) {
            cell.store(value, Ordering::Relaxed);
        }
    }

    pub fn add_to(&self, totals: &mut [u64; N]) {
        for (total, cell) in totals.iter_mut().zip(&self.0) {
            *total = total.wrapping_add(cell.load(Ordering::Relaxed));
        }
    }
}

pub fn since<const N: usize>(now: &[u64; N], earlier: &[u64; N]) -> [u64; N] {
    let mut difference = *now;
    for (now, earlier) in difference.iter_mut().zip(earlier) {
        *now = now.saturating_sub(*earlier);
    }
    difference
}

macro_rules! thread_counts {
    (
        counters { $($counter:ident: $count:expr,)+ }
        histograms { $($histogram:ident,)+ }
    ) => {
        #[derive(Debug, Default)]
        #[repr(align(128))]
        pub struct ThreadCounts {
            $(pub $counter: Cells<{ $count }>,)+
            $(pub $histogram: Histogram,)+
        }

        #[derive(Debug, Clone, PartialEq, Eq)]
        pub struct Totals {
            $(pub $counter: [u64; $count],)+
            $(pub $histogram: HistogramTotal,)+
        }

        impl Default for Totals {
            fn default() -> Self {
                Self {
                    $($counter: [0; $count],)+
                    $($histogram: HistogramTotal::default(),)+
                }
            }
        }

        impl Totals {
            fn include(&mut self, thread: &ThreadCounts) {
                $(thread.$counter.add_to(&mut self.$counter);)+
                $(thread.$histogram.add_to(&mut self.$histogram);)+
            }

            pub fn since(&self, earlier: &Self) -> Self {
                Self {
                    $($counter: since(&self.$counter, &earlier.$counter),)+
                    $($histogram: self.$histogram.since(&earlier.$histogram),)+
                }
            }
        }
    };
}

thread_counts! {
    counters {
        connections_accepted: 1,
        connections_opened: 1,
        connections_refused: ConnectionRefusal::COUNT,
        connections_closed: ConnectionEnd::COUNT,
        http_responses: HttpStatus::COUNT,
        messages: MessageType::COUNT,
        events: EventOutcome::COUNT,
        refused_events: RefusalReason::COUNT,
        authentications: 1,
        failed_authentications: AuthenticationFailure::COUNT,
        deliveries: 1,
        sent_bytes: 1,
        subscriptions_opened: 1,
        subscriptions_ended: 1,
        registrations_begun: 1,
        registrations_ended: 1,
        subscription_index_bytes: 1,
        closed_requests: ClosedReason::COUNT,
        syncs_opened: 1,
        syncs_finished: 1,
        syncs_ended: 1,
        refused_syncs: SyncRefusalReason::COUNT,
        management_calls: ManagementResult::COUNT,
        profile_notices: ProfileNotice::COUNT,
        omitted_access_log_lines: 1,
        writes_requested: 1,
        writes_decided: 1,
        write_queue_waits: WriteQueueShare::COUNT,
        query_nanos: 1,
    }
    histograms {
        event_to_ok,
        req_to_eose,
        commit,
    }
}

impl Totals {
    pub fn of<'t>(threads: impl IntoIterator<Item = &'t Arc<ThreadCounts>>) -> Self {
        let mut totals = Self::default();
        for thread in threads {
            totals.include(thread);
        }
        totals
    }

    pub fn open_connections(&self) -> u64 {
        still_open(&self.connections_opened, &self.connections_closed)
    }

    pub fn open_subscriptions(&self) -> u64 {
        still_open(&self.subscriptions_opened, &self.subscriptions_ended)
    }

    pub fn ongoing_registrations(&self) -> u64 {
        still_open(&self.registrations_begun, &self.registrations_ended)
    }

    pub fn open_syncs(&self) -> u64 {
        still_open(&self.syncs_opened, &self.syncs_ended)
    }

    pub fn writes_in_queue(&self) -> u64 {
        still_open(&self.writes_requested, &self.writes_decided)
    }
}

fn still_open(begun: &[u64], ended: &[u64]) -> u64 {
    let ended: u64 = ended.iter().sum();
    begun.iter().sum::<u64>().saturating_sub(ended)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn スレッドごとの数を合計し_前回からの差を求める() {
        let threads: Vec<Arc<ThreadCounts>> = (0..3).map(|_| Arc::default()).collect();
        for (thread, amount) in threads.iter().zip([1, 10, 100]) {
            thread.deliveries.add(0, amount);
            let stored = EventOutcome::Stored as usize;
            thread.events.add(stored, amount * 2);
            thread.connections_opened.add(0, amount);
        }
        let earlier = Totals::of(&threads);
        assert_eq!(earlier.deliveries, [111]);
        assert_eq!(earlier.events, [222, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(earlier.open_connections(), 111);

        threads[0].deliveries.add(0, 5);
        threads[1].connections_closed.add(0, 4);
        threads[2].connections_closed.add(1, 6);
        let now = Totals::of(&threads);
        assert_eq!(now.open_connections(), 101);
        let difference = now.since(&earlier);
        assert_eq!(difference.deliveries, [5]);
        assert_eq!(difference.events, [0; 8]);
        assert_eq!(difference.connections_closed, [4, 6, 0, 0, 0, 0]);
    }

    #[test]
    fn 範囲外の番号は無視する() {
        let cells = Cells::<2>::default();
        cells.add(2, 1);
        cells.set(usize::MAX, 1);
        let mut totals = [0; 2];
        cells.add_to(&mut totals);
        assert_eq!(totals, [0, 0]);
    }

    #[test]
    fn スレッドごとの数は_ほかのスレッドとキャッシュラインを共有しない() {
        const PAIR_OF_CACHE_LINES: usize = 128;
        assert_eq!(align_of::<ThreadCounts>(), PAIR_OF_CACHE_LINES);
        assert_eq!(size_of::<ThreadCounts>() % PAIR_OF_CACHE_LINES, 0);
        assert!(size_of::<ThreadCounts>() <= 2048);
        let threads: Vec<Arc<ThreadCounts>> = (0..4).map(|_| Arc::default()).collect();
        for thread in &threads {
            assert_eq!(Arc::as_ptr(thread).addr() % PAIR_OF_CACHE_LINES, 0);
        }
    }
}
