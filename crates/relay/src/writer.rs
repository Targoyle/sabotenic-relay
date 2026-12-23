use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use sabotenic_store::{Cleaned, Store, StoreError, WriteOutcome};
use tokio::sync::mpsc;

use crate::access_log::AccessLog;
use crate::admission::SourceKey;
use crate::clock::unix_now;
use crate::erasure::EraseOrder;
use crate::fair_queue::FairQueue;
use crate::flow::{
    Delivery, EventReservation, Inbox, IncomingEvent, LiveEvent, Receipt, Submitter, WriteResult,
    WriterTask,
};
use crate::free_space::{FreeSpace, SpaceWarnings};
use crate::groups::{GroupKeeper, GroupRefusal};
use crate::metrics;
use crate::moderation::Rules;
use crate::refused_events::EventRefusal;
use crate::repeated::RepeatedReports;

pub const CLEANING_BUDGET: usize = 1_024;
const WRITTEN_PER_EXTRA_CLEANING: usize = 2;
const MAX_WAITING_EVENTS: usize = 1024;
const COST_OF_RELAY_EVENTS: usize = 1;
const UNKNOWN_GROUP: WriteResult =
    WriteResult::Refused(EventRefusal::Group(GroupRefusal::UnknownGroup));

#[derive(Debug, Clone, Copy)]
pub struct WriterOptions {
    pub budget: usize,
    pub commit_interval: Duration,
    pub clean_up_interval: Duration,
    pub commits_may_be_unsynced: bool,
}

pub struct Writer {
    store: Store,
    options: WriterOptions,
    tasks: Receiver<WriterTask>,
    inboxes: Vec<mpsc::Sender<Inbox>>,
    free_space: FreeSpace,
    access_log: Option<AccessLog>,
    rules: Arc<Rules>,
    waiting: FairQueue<QueuedFor, Box<IncomingEvent>>,
    pace: CommitPace,
    just_written: usize,
    is_refusing: bool,
    vanish_limit_reports: RepeatedReports<()>,
    refusal_reports: RepeatedReports<bool>,
    space_warnings: SpaceWarnings,
    groups: Option<GroupKeeper>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum QueuedFor {
    Client(SourceKey),
    Relay,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Backlog {
    Remains,
    Cleared,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Write,
    Erased,
    CleanUp,
    Stop,
}

#[derive(Debug, Clone, Copy)]
struct CommitPace {
    interval: Duration,
    counting_from: Option<Instant>,
}

impl CommitPace {
    fn new(interval: Duration) -> Self {
        Self {
            interval,
            counting_from: None,
        }
    }

    fn note_write(&mut self, started_at: Instant, left_over: usize) {
        self.counting_from = (left_over == 0).then_some(started_at);
    }

    fn time_left(&self, now: Instant, waiting: usize) -> Option<Duration> {
        match self.counting_from {
            _ if waiting == 0 => None,
            Some(started_at) if waiting < MAX_WAITING_EVENTS => {
                let elapsed = now.saturating_duration_since(started_at);
                Some(self.interval.saturating_sub(elapsed))
            }
            _ => Some(Duration::ZERO),
        }
    }
}

fn next_step(until_write: Option<Duration>, until_clean_up: Duration) -> (Step, Duration) {
    match until_write {
        Some(until_write) if until_write <= until_clean_up => (Step::Write, until_write),
        _ => (Step::CleanUp, until_clean_up),
    }
}

fn cleaning_budget(write_budget: usize, just_written: usize) -> usize {
    let extra = just_written / WRITTEN_PER_EXTRA_CLEANING;
    write_budget
        .min(CLEANING_BUDGET)
        .max(just_written.saturating_add(extra))
}

fn in_order_of_arrival(
    refusals: Vec<Option<EventRefusal>>,
    written: Vec<WriteResult>,
) -> Vec<WriteResult> {
    let mut written = written.into_iter();
    refusals
        .into_iter()
        .map_while(|refusal| match refusal {
            Some(refusal) => Some(WriteResult::Refused(refusal)),
            None => written.next(),
        })
        .collect()
}

impl Writer {
    pub fn new(
        store: Store,
        options: WriterOptions,
        tasks: Receiver<WriterTask>,
        inboxes: Vec<mpsc::Sender<Inbox>>,
        free_space: FreeSpace,
        access_log: Option<AccessLog>,
        rules: Arc<Rules>,
    ) -> Self {
        Self {
            store,
            options,
            tasks,
            inboxes,
            free_space,
            access_log,
            rules,
            waiting: FairQueue::default(),
            pace: CommitPace::new(options.commit_interval),
            just_written: 0,
            is_refusing: false,
            vanish_limit_reports: RepeatedReports::default(),
            refusal_reports: RepeatedReports::default(),
            space_warnings: SpaceWarnings::default(),
            groups: None,
        }
    }

    pub fn with_groups(self, groups: Option<GroupKeeper>) -> Self {
        Self { groups, ..self }
    }

    pub fn run(mut self) {
        let mut next_clean_up = Instant::now();
        self.measure_free_space();
        loop {
            let after_writing = match self.receive_until_next_step(next_clean_up) {
                Step::Write => self.write_waiting(unix_now()),
                Step::Erased => Backlog::Remains,
                Step::CleanUp => Backlog::Cleared,
                Step::Stop => break,
            };
            if after_writing == Backlog::Remains || Instant::now() >= next_clean_up {
                next_clean_up = match self.clean_up(unix_now()) {
                    Backlog::Remains => Instant::now(),
                    Backlog::Cleared => {
                        self.sync_deferred_commits();
                        Instant::now() + self.options.clean_up_interval
                    }
                };
            }
            self.measure_free_space();
        }
        self.sync_deferred_commits();
    }

    fn measure_free_space(&mut self) {
        match self.store.space() {
            Ok(space) => {
                self.free_space.update(space);
                self.space_warnings
                    .report(space, tokio::time::Instant::now());
            }
            Err(error) => tracing::error!(%error, "cannot measure the free storage space"),
        }
    }

    fn enqueue(&mut self, incoming: Box<IncomingEvent>) {
        let (queued_for, cost) = match &incoming.submitter {
            Submitter::Client { client, charge } => {
                (QueuedFor::Client(client.source.into()), charge.units())
            }
            Submitter::Relay => (QueuedFor::Relay, COST_OF_RELAY_EVENTS),
        };
        self.waiting.push(queued_for, cost, incoming);
    }

    fn receive_until_next_step(&mut self, next_clean_up: Instant) -> Step {
        loop {
            let now = Instant::now();
            let until_clean_up = next_clean_up.saturating_duration_since(now);
            let until_write = self.pace.time_left(now, self.waiting.len());
            let (step, wait) = next_step(until_write, until_clean_up);
            if step == Step::Write && wait.is_zero() {
                return step;
            }
            match self.tasks.recv_timeout(wait) {
                Ok(WriterTask::Store(incoming)) => self.enqueue(incoming),
                Ok(WriterTask::Erase(order)) => {
                    self.erase(order);
                    return Step::Erased;
                }
                Err(RecvTimeoutError::Timeout) => return step,
                Err(RecvTimeoutError::Disconnected) if self.waiting.is_empty() => {
                    return Step::Stop;
                }
                Err(RecvTimeoutError::Disconnected) => return Step::Write,
            }
        }
    }

    fn write_waiting(&mut self, now: u64) -> Backlog {
        while let Ok(task) = self.tasks.try_recv() {
            match task {
                WriterTask::Store(incoming) => self.enqueue(incoming),
                WriterTask::Erase(order) => self.erase(order),
            }
        }
        let started_at = Instant::now();
        let batch = || self.waiting.iter().take(MAX_WAITING_EVENTS);
        let refusals: Vec<Option<EventRefusal>> =
            batch().map(|incoming| self.refuse(incoming)).collect();
        let items = batch()
            .zip(&refusals)
            .filter(|(_, refusal)| refusal.is_none())
            .map(|(incoming, _)| incoming.to_write());
        let budget = self.options.budget;
        let written: Result<(Vec<WriteResult>, usize, Cleaned), StoreError> = match &mut self.groups
        {
            None => self.store.write_batch(items, now, budget).map(|written| {
                let results = written.outcomes.into_iter().map(WriteResult::Decided);
                (results.collect(), written.spent, written.cleaned)
            }),
            Some(groups) => self
                .store
                .write_judged_batch(items, now, budget, groups.at(now))
                .map(|judged| {
                    let results = judged.outcomes.into_iter().map(WriteResult::from);
                    (results.collect(), judged.spent, judged.cleaned)
                }),
        };
        let (written, backlog) = match written {
            Ok((results, spent, cleaned)) => {
                self.just_written = spent;
                self.note_results(&results);
                (results, self.backlog_after(cleaned))
            }
            Err(error) => {
                tracing::error!(%error, "cannot store events");
                (vec![WriteResult::Failed], Backlog::Cleared)
            }
        };
        let results = in_order_of_arrival(refusals, written);
        metrics::observe_commit(started_at.elapsed(), results.len());
        let additions = self.groups.as_mut().map(GroupKeeper::settle);
        self.announce(results, additions.unwrap_or_default());
        self.pace.note_write(started_at, self.waiting.len());
        match self.groups.as_ref().is_some_and(GroupKeeper::is_removing) {
            true => Backlog::Remains,
            false => backlog,
        }
    }

    fn refuse(&self, incoming: &IncomingEvent) -> Option<EventRefusal> {
        match incoming.submitter {
            Submitter::Client { .. } if incoming.asks_to_vanish => None,
            Submitter::Client { .. } => {
                let configured_kinds = self.rules.configured_kinds();
                self.rules.refuse(configured_kinds, &incoming.live.event)
            }
            Submitter::Relay => None,
        }
    }

    fn erase(&self, order: EraseOrder) {
        let banned = order.banned;
        let erased = banned
            .erase_unless_unbanned(&self.store, &self.rules)
            .and_then(|has_erased| self.sync_if_deferred().map(|()| has_erased));
        match &erased {
            Ok(has_erased) => tracing::info!(?banned, has_erased, "erasing banned events"),
            Err(error) => tracing::error!(?banned, %error, "cannot erase banned events"),
        }
        order.report(erased.is_ok());
    }

    fn announce(&mut self, results: Vec<WriteResult>, additions: Vec<LiveEvent>) {
        let mut receipts: Vec<Vec<Receipt>> = self.inboxes.iter().map(|_| Vec::new()).collect();
        let mut events: Vec<LiveEvent> = Vec::new();
        let mut reservations: Vec<EventReservation> = Vec::new();
        for result in results {
            let Some(incoming) = self.waiting.pop() else {
                break;
            };
            let event = &incoming.live.event;
            let is_accepted =
                matches!(result, WriteResult::Decided(outcome) if outcome.should_broadcast());
            match incoming.submitter {
                Submitter::Client { client, charge } => {
                    metrics::count_event(result.into());
                    if let Some(log) = &self.access_log {
                        log.event(client, event, result.into());
                    }
                    if let Some(receipts) = receipts.get_mut(client.worker) {
                        receipts.push(Receipt {
                            conn: client.conn,
                            event_id: event.id,
                            result,
                        });
                    }
                    if matches!(result, WriteResult::Decided(outcome) if has_used_quota(outcome)) {
                        charge.keep();
                    }
                }
                Submitter::Relay if is_accepted => {
                    tracing::debug!(kind = event.kind, "stored an event of the relay");
                }
                Submitter::Relay if result == UNKNOWN_GROUP => {
                    tracing::debug!(kind = event.kind, "left out the state of a deleted group");
                }
                Submitter::Relay => {
                    tracing::error!(
                        kind = event.kind,
                        ?result,
                        "cannot store an event of the relay"
                    );
                }
            }
            if is_accepted {
                events.push(incoming.live);
                reservations.push(incoming.reservation);
            }
        }
        events.extend(additions);
        let delivery = (!events.is_empty()).then(|| Delivery::new(events, reservations));
        for (inbox, receipts) in self.inboxes.iter().zip(receipts) {
            if receipts.is_empty() && delivery.is_none() {
                continue;
            }
            let _ = inbox.blocking_send(Inbox::Written {
                receipts,
                delivery: delivery.clone(),
            });
        }
    }

    fn clean_up(&mut self, now: u64) -> Backlog {
        let just_written = std::mem::take(&mut self.just_written);
        let budget = cleaning_budget(self.options.budget, just_written);
        match self.store.clean_up(now, budget) {
            Ok(cleaned) if cleaned.has_backlog => self.backlog_after(cleaned),
            Ok(cleaned) => {
                self.backlog_after(cleaned);
                self.remove_events_of_deleted_groups(now)
            }
            Err(error) => {
                tracing::error!(%error, "cannot clean up events scheduled for removal");
                Backlog::Cleared
            }
        }
    }

    fn remove_events_of_deleted_groups(&mut self, now: u64) -> Backlog {
        let Some(groups) = &mut self.groups else {
            return Backlog::Cleared;
        };
        if let Err(error) = groups.forget_old_deletions(&self.store, now) {
            tracing::error!(%error, "cannot forget old deletions of groups");
        }
        if !groups.is_removing() {
            return Backlog::Cleared;
        }
        match groups.remove_some(&self.store, cleaning_budget(self.options.budget, 0)) {
            Ok(_) => Backlog::Remains,
            Err(error) => {
                tracing::error!(%error, "cannot remove the events of a deleted group");
                Backlog::Cleared
            }
        }
    }

    fn backlog_after(&self, cleaned: Cleaned) -> Backlog {
        if cleaned.removed > 0 {
            tracing::debug!(removed = cleaned.removed, "finished removing events");
        }
        if cleaned.damaged > 0 {
            tracing::error!(
                damaged = cleaned.damaged,
                "some entries are corrupt and cannot be removed in the usual way"
            );
        }
        if cleaned.has_backlog {
            Backlog::Remains
        } else {
            Backlog::Cleared
        }
    }

    fn sync_if_deferred(&self) -> Result<(), StoreError> {
        if self.options.commits_may_be_unsynced {
            self.store.sync()?;
        }
        Ok(())
    }

    fn sync_deferred_commits(&self) {
        if let Err(error) = self.sync_if_deferred() {
            tracing::error!(%error, "cannot sync writes to the disk");
        }
    }

    fn note_results(&mut self, results: &[WriteResult]) {
        if results.contains(&WriteResult::Decided(WriteOutcome::VanishLimitReached))
            && let Some(unreported) = self
                .vanish_limit_reports
                .due((), tokio::time::Instant::now())
        {
            tracing::error!(
                unreported,
                "refusing requests to vanish; storage.max_vanish_marks is reached"
            );
        }
        let is_stored =
            |result: &WriteResult| matches!(result, WriteResult::Decided(o) if o.is_stored());
        let is_refusing = if results.contains(&WriteResult::Decided(WriteOutcome::Full)) {
            true
        } else if results.iter().any(is_stored) {
            false
        } else {
            return;
        };
        if self.is_refusing == is_refusing {
            return;
        }
        self.is_refusing = is_refusing;
        let now = tokio::time::Instant::now();
        let Some(unreported) = self.refusal_reports.due(is_refusing, now) else {
            return;
        };
        if is_refusing {
            tracing::error!(unreported, "not enough space left; refusing new events");
        } else {
            tracing::info!(unreported, "events can be stored again");
        }
    }
}

fn has_used_quota(outcome: WriteOutcome) -> bool {
    outcome.is_stored() || outcome == WriteOutcome::VanishLimitReached
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;
    use std::thread::JoinHandle;

    use sabotenic_proto::Event;
    use sabotenic_proto::signing::SigningKey;
    use tokio::sync::mpsc::error::TryRecvError;

    use super::*;
    use crate::clock::Clock;
    use crate::config::{Config, Creators, Groups, Limits};
    use crate::erasure::{Banned, Eraser};
    use crate::flow::{Client, EventBody, EventBudget};
    use crate::groups::{KIND_CREATE_GROUP, KIND_JOIN_REQUEST, LiveGroups, Registry};
    use crate::memory::MemoryTotal;
    use crate::metrics::{Metrics, RefusalReason};
    use crate::moderation::{Decision, Moderation};
    use crate::publisher::{Publisher, PublisherParts};
    use crate::quota::{Quota, StorageCost, Usage, UsageLimits};
    use crate::test_support::{TemporaryDir, temporary_store};

    const HOUR: Duration = Duration::from_secs(60 * 60);
    const PATIENCE: Duration = Duration::from_secs(10);
    const QUIET: Duration = Duration::from_millis(100);
    const STORED: WriteResult = WriteResult::Decided(WriteOutcome::Stored);
    const DUPLICATE: WriteResult = WriteResult::Decided(WriteOutcome::Duplicate);

    struct Bench {
        store: Store,
        _dir: TemporaryDir,
        budget: EventBudget,
        inboxes: Vec<mpsc::Receiver<Inbox>>,
        writer: Writer,
        tasks: std::sync::mpsc::Sender<WriterTask>,
        moderation: Arc<Moderation>,
        metrics: Metrics,
    }

    struct Running {
        store: Store,
        _dir: TemporaryDir,
        budget: EventBudget,
        inbox: mpsc::Receiver<Inbox>,
        tasks: std::sync::mpsc::Sender<WriterTask>,
        moderation: Arc<Moderation>,
        writer: JoinHandle<()>,
        other_worker: JoinHandle<()>,
    }

    fn options(budget: usize) -> WriterOptions {
        WriterOptions {
            budget,
            commit_interval: HOUR,
            clean_up_interval: Duration::from_secs(60),
            commits_may_be_unsynced: false,
        }
    }

    fn bench(map_size: usize, budget: usize) -> Bench {
        bench_with(map_size, options(budget))
    }

    fn bench_with(map_size: usize, options: WriterOptions) -> Bench {
        let (store, dir) = temporary_store(map_size);
        let (tasks, receiver) = std::sync::mpsc::channel();
        let moderation = Arc::new(Moderation::open(&Config::default(), None).unwrap());
        let (senders, inboxes) = (0..2).map(|_| mpsc::channel(16)).unzip();
        Bench {
            writer: Writer::new(
                store.clone(),
                options,
                receiver,
                senders,
                FreeSpace::default(),
                None,
                moderation.rules(),
            ),
            store,
            _dir: dir,
            budget: EventBudget::new(64 * 1024 * 1024),
            inboxes,
            tasks,
            moderation,
            metrics: Metrics::default(),
        }
    }

    fn incoming_event(
        budget: &EventBudget,
        worker: usize,
        conn: u64,
        event: Event,
    ) -> IncomingEvent {
        incoming_event_from([192, 0, 2, 1], budget, worker, conn, event)
    }

    fn incoming_event_from(
        address: [u8; 4],
        budget: &EventBudget,
        worker: usize,
        conn: u64,
        event: Event,
    ) -> IncomingEvent {
        let mut json = Vec::new();
        event.write_json(&mut json);
        let live = LiveEvent {
            event,
            body: EventBody::from_json(json, &MemoryTotal::default()),
        };
        IncomingEvent {
            submitter: Submitter::Client {
                client: Client {
                    worker,
                    conn,
                    source: IpAddr::from(address).into(),
                },
                charge: Quota::unlimited()
                    .charge(
                        StorageCost::of(&live.event, live.body.json()),
                        None,
                        tokio::time::Instant::now(),
                    )
                    .unwrap(),
            },
            asks_to_vanish: false,
            reservation: Quota::unlimited().try_reserve(budget, &live).unwrap(),
            live,
        }
    }

    impl Bench {
        fn send(&self, worker: usize, conn: u64, event: Event) {
            let incoming = incoming_event(&self.budget, worker, conn, event);
            self.tasks.send(incoming.into()).unwrap();
        }

        fn start(self) -> Running {
            let Self {
                store,
                _dir,
                budget,
                mut inboxes,
                writer,
                tasks,
                moderation,
                metrics,
            } = self;
            let recorder = metrics.recorder();
            let mut others = inboxes.pop().unwrap();
            Running {
                store,
                _dir,
                budget,
                inbox: inboxes.pop().unwrap(),
                tasks,
                moderation,
                writer: std::thread::spawn(move || {
                    recorder.count_on_this_thread();
                    writer.run();
                }),
                other_worker: std::thread::spawn(move || while others.blocking_recv().is_some() {}),
            }
        }

        fn run_to_end(self) -> (Vec<WriteResult>, TemporaryDir) {
            let (messages, dir) = self.start().close();
            (messages.concat(), dir)
        }
    }

    impl Running {
        fn send(&self, event: &Event) {
            let incoming = incoming_event(&self.budget, 0, 1, event.clone());
            self.tasks.send(incoming.into()).unwrap();
        }

        fn next_message_within(&mut self, limit: Duration) -> Option<Vec<WriteResult>> {
            next_message_within(&mut self.inbox, limit)
        }

        fn close(self) -> (Vec<Vec<WriteResult>>, TemporaryDir) {
            let Self {
                mut inbox,
                tasks,
                writer,
                other_worker,
                _dir,
                ..
            } = self;
            drop(tasks);
            let next_message = || next_message_within(&mut inbox, PATIENCE);
            let messages = std::iter::from_fn(next_message).collect();
            assert!(
                matches!(inbox.try_recv(), Err(TryRecvError::Disconnected)),
                "閉じたら止まるはず"
            );
            writer.join().unwrap();
            other_worker.join().unwrap();
            (messages, _dir)
        }
    }

    fn next_message_within(
        inbox: &mut mpsc::Receiver<Inbox>,
        limit: Duration,
    ) -> Option<Vec<WriteResult>> {
        let deadline = Instant::now() + limit;
        loop {
            match inbox.try_recv() {
                Ok(Inbox::Written { receipts, .. }) => {
                    return Some(receipts.iter().map(|receipt| receipt.result).collect());
                }
                Ok(other) => panic!("書き込みの結果が届くはず: {other:?}"),
                Err(TryRecvError::Empty) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(_) => return None,
            }
        }
    }

    fn note(created_at: u64, content: String) -> Event {
        SigningKey::from_seed(7).sign_event(created_at, 1, vec![], content)
    }

    fn expired_note() -> Event {
        let tags = vec![vec!["expiration".to_owned(), "1000".to_owned()]];
        SigningKey::from_seed(7).sign_event(1, 1, tags, "")
    }

    fn store_before_it_expires(store: &Store, event: &Event) {
        let mut json = Vec::new();
        event.write_json(&mut json);
        let written = store.write_batch([(event, &json[..])], 999, 64);
        assert_eq!(written.unwrap().outcomes, [WriteOutcome::Stored]);
    }

    fn is_removed_in_time(store: &Store, event: &Event) -> bool {
        let deadline = Instant::now() + PATIENCE;
        while store.contains(&event.id).unwrap() || store.stats().unwrap().removing > 0 {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }

    #[test]
    fn 書き込みまで待つ時間は_前の書き込みの始まりから数え_まばらなら待たない() {
        let interval = Duration::from_millis(100);
        let start = Instant::now();
        let after = |ms| start + Duration::from_millis(ms);
        let mut pace = CommitPace::new(interval);
        assert_eq!(pace.time_left(start, 0), None);
        assert_eq!(pace.time_left(start, 1), Some(Duration::ZERO));

        pace.note_write(after(50), 0);
        assert_eq!(pace.time_left(after(80), 0), None);
        for (now, left) in [(0, 100), (50, 100), (80, 70), (150, 0), (5000, 0)] {
            assert_eq!(
                pace.time_left(after(now), 1),
                Some(Duration::from_millis(left)),
                "{now}"
            );
        }
    }

    #[test]
    fn 上限まで集まったか_前の書き込みの残りがあれば待たない() {
        let start = Instant::now();
        let mut pace = CommitPace::new(HOUR);
        pace.note_write(start, 0);
        assert_eq!(pace.time_left(start, MAX_WAITING_EVENTS - 1), Some(HOUR));
        assert_eq!(
            pace.time_left(start, MAX_WAITING_EVENTS),
            Some(Duration::ZERO)
        );
        pace.note_write(start, 3);
        assert_eq!(pace.time_left(start, 3), Some(Duration::ZERO));
        pace.note_write(start, 0);
        assert_eq!(pace.time_left(start, 3), Some(HOUR));
    }

    #[test]
    fn 間隔が_0_なら待たない() {
        let start = Instant::now();
        let mut pace = CommitPace::new(Duration::ZERO);
        pace.note_write(start, 0);
        assert_eq!(pace.time_left(start, 1), Some(Duration::ZERO));
    }

    #[test]
    fn 書き込みとクリーンアップの時刻が重なれば書き込みを優先し_待機中にクリーンアップ時刻が来れば実行する()
     {
        let ms = Duration::from_millis;
        for (until_write, until_clean_up, expected) in [
            (None, ms(7), (Step::CleanUp, ms(7))),
            (None, ms(0), (Step::CleanUp, ms(0))),
            (Some(ms(0)), ms(0), (Step::Write, ms(0))),
            (Some(ms(0)), ms(7), (Step::Write, ms(0))),
            (Some(ms(3)), ms(7), (Step::Write, ms(3))),
            (Some(ms(3)), ms(0), (Step::CleanUp, ms(0))),
        ] {
            assert_eq!(next_step(until_write, until_clean_up), expected);
        }
    }

    #[test]
    fn 初回の_1_件は即時書き込み_待機中に届いた分は終了時にバッチコミットする() {
        let mut running = bench(8 * 1024 * 1024, 4096).start();
        let (second, third) = (note(2, "b".to_owned()), note(3, "c".to_owned()));
        running.send(&note(1, "a".to_owned()));
        assert_eq!(running.next_message_within(PATIENCE), Some(vec![STORED]));
        running.send(&second);
        assert_eq!(running.next_message_within(QUIET), None);
        running.send(&third);
        running.send(&second);
        assert_eq!(running.next_message_within(QUIET), None);
        let store = running.store.clone();
        assert!(!store.contains(&second.id).unwrap());
        let (messages, _dir) = running.close();
        assert_eq!(messages, [[STORED, STORED, DUPLICATE]]);
        assert!(store.contains(&second.id).unwrap() && store.contains(&third.id).unwrap());
    }

    #[test]
    fn 間隔が過ぎたら_次の依頼が来なくても_待っていた分を書く() {
        let interval = Duration::from_millis(300);
        let options = WriterOptions {
            commit_interval: interval,
            ..options(64)
        };
        let mut running = bench_with(8 * 1024 * 1024, options).start();
        let started_at = Instant::now();
        for created_at in [1, 2] {
            running.send(&note(created_at, "a".to_owned()));
            assert_eq!(running.next_message_within(PATIENCE), Some(vec![STORED]));
        }
        assert!(started_at.elapsed() >= interval);
        assert!(running.close().0.is_empty());
    }

    #[test]
    fn バッチ上限件数に達したら間隔を待たずに書き込む() {
        let mut running = bench(8 * 1024 * 1024, 4096).start();
        let event = note(1, "a".to_owned());
        running.send(&event);
        assert_eq!(running.next_message_within(PATIENCE), Some(vec![STORED]));
        for _ in 1..MAX_WAITING_EVENTS {
            running.send(&event);
        }
        assert_eq!(running.next_message_within(QUIET), None);
        running.send(&event);
        assert_eq!(
            running.next_message_within(PATIENCE),
            Some(vec![DUPLICATE; MAX_WAITING_EVENTS])
        );
        assert!(running.close().0.is_empty());
    }

    #[test]
    fn コスト上限で切り上げた残りは間隔を待たずに続けて書き込む() {
        let bench = bench(8 * 1024 * 1024, 1);
        for created_at in 0..5 {
            bench.send(0, 1, note(created_at, "a".to_owned()));
        }
        let mut running = bench.start();
        for _ in 0..5 {
            assert_eq!(running.next_message_within(PATIENCE), Some(vec![STORED]));
        }
        assert!(running.close().0.is_empty());
    }

    #[test]
    fn 書き込み待機中もクリーンアップは進行する() {
        let options = WriterOptions {
            clean_up_interval: Duration::from_millis(50),
            ..options(1)
        };
        let mut running = bench_with(8 * 1024 * 1024, options).start();
        running.send(&note(1, "a".to_owned()));
        assert_eq!(running.next_message_within(PATIENCE), Some(vec![STORED]));
        running.send(&note(2, "b".to_owned()));
        let expired = expired_note();
        store_before_it_expires(&running.store, &expired);
        assert!(is_removed_in_time(&running.store, &expired));
        assert_eq!(running.next_message_within(Duration::ZERO), None);
        assert_eq!(running.close().0, [[STORED]]);
    }

    #[test]
    fn 残っている依頼を書き終えてから止まり_結果は元のワーカーへ_イベントは全員へ届く() {
        let bench = bench(8 * 1024 * 1024, 64);
        let (first, second) = (note(1, "a".to_owned()), note(2, "b".to_owned()));
        bench.send(0, 10, first.clone());
        bench.send(1, 11, second.clone());
        bench.send(1, 12, first.clone());
        let Bench {
            store,
            writer,
            tasks,
            mut inboxes,
            _dir,
            ..
        } = bench;
        drop(tasks);
        writer.run();
        assert!(store.contains(&first.id).unwrap() && store.contains(&second.id).unwrap());

        let mut seen = Vec::new();
        for inbox in &mut inboxes {
            let Some(Inbox::Written { receipts, delivery }) = inbox.blocking_recv() else {
                panic!("書き込みの結果が届くはず");
            };
            let results: Vec<_> = receipts.iter().map(|r| (r.conn, r.result)).collect();
            seen.push((results, delivery.unwrap().events.len()));
        }
        let decided = WriteResult::Decided;
        assert_eq!(
            seen,
            [
                (vec![(10, decided(WriteOutcome::Stored))], 2),
                (
                    vec![
                        (11, decided(WriteOutcome::Stored)),
                        (12, decided(WriteOutcome::Duplicate))
                    ],
                    2
                ),
            ]
        );
    }

    #[test]
    fn 容量超過の_1_件は同一バッチの他イベントに影響しない() {
        let bench = bench(1024 * 1024, 4096);
        let huge = note(1, "x".repeat(4 * 1024 * 1024));
        let small = note(2, "small".to_owned());
        for event in [&small, &huge, &note(3, "last".to_owned())] {
            bench.send(0, 1, event.clone());
        }
        let store = bench.store.clone();
        let (results, _dir) = bench.run_to_end();
        assert_eq!(
            results,
            [
                WriteResult::Decided(WriteOutcome::Stored),
                WriteResult::Decided(WriteOutcome::Full),
                WriteResult::Decided(WriteOutcome::Stored),
            ]
        );
        assert!(store.contains(&small.id).unwrap() && !store.contains(&huge.id).unwrap());
    }

    #[test]
    fn コスト上限で切り上げた残りも順序どおりに書き込む() {
        let bench = bench(8 * 1024 * 1024, 1);
        let events: Vec<_> = (0..10).map(|i| note(i, format!("{i}"))).collect();
        for event in &events {
            bench.send(0, 1, event.clone());
        }
        let store = bench.store.clone();
        let (results, _dir) = bench.run_to_end();
        assert_eq!(
            results,
            [WriteResult::Decided(WriteOutcome::Stored); 10].to_vec()
        );
        assert!(
            events
                .iter()
                .all(|event| store.contains(&event.id).unwrap())
        );
    }

    #[test]
    fn 多数イベント対象の削除リクエストは書き込みの合間に段階的にクリーンアップされる() {
        let bench = bench(8 * 1024 * 1024, 16);
        let key = SigningKey::from_seed(7);
        let events: Vec<_> = (0..40).map(|i| note(i, format!("{i}"))).collect();
        let targets = events
            .iter()
            .map(|event| vec!["e".to_owned(), sabotenic_proto::hex::encode(&event.id)])
            .collect();
        for event in &events {
            bench.send(0, 1, event.clone());
        }
        bench.send(0, 1, key.sign_event(100, 5, targets, ""));
        for i in 0..40 {
            bench.send(0, 1, note(200 + i, format!("later {i}")));
        }
        let store = bench.store.clone();
        let (results, _dir) = bench.run_to_end();
        assert_eq!(results.len(), 81);
        assert!(
            results
                .iter()
                .all(|result| *result == WriteResult::Decided(WriteOutcome::Stored))
        );
        let stats = store.stats().unwrap();
        assert_eq!(stats.events, 41);
        assert!(stats.removing < 40, "{stats:?}");
    }

    #[test]
    fn クリーンアップの処理量は_直前の書き込みが多いときだけ_書いた分とその半分まで増やす() {
        for (write_budget, just_written, expected) in [
            (4_096, 0, 1_024),
            (4_096, 600, 1_024),
            (4_096, 1_024, 1_536),
            (4_096, 4_096, 6_144),
            (256, 0, 256),
            (256, 256, 384),
            (4_096, usize::MAX, usize::MAX),
        ] {
            assert_eq!(cleaning_budget(write_budget, just_written), expected);
        }
    }

    const FULL_BUDGET: usize = 4 * CLEANING_BUDGET;
    const EVENTS_PER_FULL_BATCH: u32 = 512;
    const NOON: u64 = 1_000_000;

    fn unsigned(n: u32, pubkey: u8, kind: u32, expiration: Option<u64>) -> Event {
        let mut id = [0; 32];
        id[..4].copy_from_slice(&n.to_be_bytes());
        let tag = expiration.map(|at| vec!["expiration".to_owned(), at.to_string()]);
        Event {
            id,
            pubkey: [pubkey; 32],
            created_at: u64::from(n),
            kind: kind as u16,
            tags: tag.into_iter().collect(),
            content: String::new(),
            sig: [0; 64],
        }
    }

    fn bench_without_readers() -> Bench {
        let mut bench = bench(64 * 1024 * 1024, FULL_BUDGET);
        bench.inboxes.clear();
        bench
    }

    impl Bench {
        fn write_and_clean_up(&mut self, now: u64) {
            if self.writer.write_waiting(now) == Backlog::Remains {
                self.writer.clean_up(now);
            }
        }
    }

    #[test]
    fn 置き換えを上限いっぱいまで書き込み続けても_消し終えていないイベントが増え続けない() {
        const ADDRESSES: u32 = 1_000;
        const ROUNDS: u32 = 8;
        let mut bench = bench_without_readers();
        for n in 0..ADDRESSES * ROUNDS {
            bench.send(0, 1, unsigned(n, 1, 10_000 + n % ADDRESSES, None));
        }
        let mut left = Vec::new();
        while left.is_empty() || !bench.writer.waiting.is_empty() {
            bench.write_and_clean_up(NOON);
            left.push(bench.store.stats().unwrap().removing);
        }
        assert!(left.len() > 10, "{left:?}");
        assert!(left.iter().all(|left| *left < 100), "{left:?}");
        assert_eq!(bench.store.stats().unwrap().events, u64::from(ADDRESSES));
    }

    #[test]
    fn 期限付きの置き換えを上限いっぱいまで書き込み続けても_禁止による消去が進む() {
        const ADDRESSES: u32 = 2 * EVENTS_PER_FULL_BATCH;
        const BANNED: u32 = 300;
        const BATCHES: u32 = 8;
        let mut bench = bench_without_readers();
        for n in 0..BANNED {
            store_before_it_expires(&bench.store, &unsigned(1_000_000 + n, 2, 1, None));
        }
        let replacement = |n| unsigned(n, 1, 10_000 + n % ADDRESSES, Some(2 * NOON));
        for n in 0..ADDRESSES + BATCHES * EVENTS_PER_FULL_BATCH {
            bench.send(0, 1, replacement(n));
        }
        for _ in 0..ADDRESSES / EVENTS_PER_FULL_BATCH {
            bench.write_and_clean_up(NOON);
        }
        assert!(bench.store.erase_author(&[2; 32], &[]).unwrap());
        for _ in 0..BATCHES {
            assert!(!bench.writer.waiting.is_empty());
            bench.write_and_clean_up(NOON);
        }
        assert!(bench.writer.waiting.is_empty());
        let stats = bench.store.stats().unwrap();
        assert_eq!((stats.erasing_banned, stats.removing), (0, 0), "{stats:?}");
        assert_eq!(stats.events, u64::from(ADDRESSES));
    }

    #[test]
    fn 期限切れになるイベントを上限いっぱいまで書き込み続けても_消し終えていないイベントが増えない()
    {
        const BATCHES: u32 = 12;
        let mut bench = bench_without_readers();
        let written_at = |n: u32| NOON + u64::from(n / EVENTS_PER_FULL_BATCH);
        for n in 0..BATCHES * EVENTS_PER_FULL_BATCH {
            bench.send(0, 1, unsigned(n, 1, 10_000 + n, Some(written_at(n) + 1)));
        }
        let mut left = Vec::new();
        for batch in 0..BATCHES {
            bench.write_and_clean_up(NOON + u64::from(batch));
            let stats = bench.store.stats().unwrap();
            left.push(stats.events + stats.removing);
        }
        assert!(bench.writer.waiting.is_empty());
        let one_batch = u64::from(EVENTS_PER_FULL_BATCH);
        assert_eq!(left, [one_batch; BATCHES as usize]);
    }

    fn receipts_in_order(bench: Bench) -> Vec<Receipt> {
        let Running {
            mut inbox,
            tasks,
            writer,
            other_worker,
            ..
        } = bench.start();
        drop(tasks);
        let mut all = Vec::new();
        while let Some(message) = inbox.blocking_recv() {
            let Inbox::Written { receipts, .. } = message else {
                panic!("書き込みの結果が届くはず");
            };
            all.extend(receipts);
        }
        writer.join().unwrap();
        other_worker.join().unwrap();
        all
    }

    #[test]
    fn 重い依頼を続けて送る接続元があっても_ほかの接続元の依頼を先に書き_接続内の順序は変えない() {
        const HEAVY: usize = 20;
        let bench = bench(8 * 1024 * 1024, 64);
        let key = SigningKey::from_seed(7);
        let heavy: Vec<Event> = (0..HEAVY)
            .map(|n| {
                let tags = (0..100)
                    .map(|tag| vec!["t".to_owned(), format!("{n}-{tag}")])
                    .collect();
                key.sign_event(1, 1, tags, "")
            })
            .collect();
        let post = note(1, "light".to_owned());
        let target = vec!["e".to_owned(), sabotenic_proto::hex::encode(&post.id)];
        let deletion = key.sign_event(2, 5, vec![target], "");
        for event in &heavy {
            bench.send(0, 1, event.clone());
        }
        for event in [&post, &deletion] {
            let incoming = incoming_event_from([192, 0, 2, 2], &bench.budget, 0, 2, event.clone());
            bench.tasks.send(incoming.into()).unwrap();
        }
        let store = bench.store.clone();
        let receipts = receipts_in_order(bench);
        assert!(receipts.iter().all(|receipt| receipt.result == STORED));
        let ids_of = |conn| -> Vec<_> {
            let of_conn = receipts.iter().filter(|receipt| receipt.conn == conn);
            of_conn.map(|receipt| receipt.event_id).collect()
        };
        assert_eq!(ids_of(1), heavy.iter().map(|e| e.id).collect::<Vec<_>>());
        assert_eq!(ids_of(2), [post.id, deletion.id]);
        let last_light = receipts.iter().rposition(|receipt| receipt.conn == 2);
        assert!(last_light.unwrap() <= 3, "{last_light:?}");
        assert!(!store.contains(&post.id).unwrap());
    }

    #[test]
    fn リレーのイベントは_利用者のイベントより先に_発行した順で書き込む() {
        let mut bench = bench(8 * 1024 * 1024, 4096);
        for n in 0..5 {
            bench.send(0, 1, note(n, "x".repeat(1000)));
        }
        let of_relay: Vec<Event> = (0..3).map(|n| note(n, "relay".to_owned())).collect();
        for event in &of_relay {
            let mut incoming = incoming_event(&bench.budget, 0, 1, event.clone());
            incoming.submitter = Submitter::Relay;
            bench.tasks.send(incoming.into()).unwrap();
        }
        while let Ok(WriterTask::Store(incoming)) = bench.writer.tasks.try_recv() {
            bench.writer.enqueue(incoming);
        }
        let waiting = bench.writer.waiting.iter().take(of_relay.len());
        let first: Vec<_> = waiting.map(|incoming| incoming.live.event.id).collect();
        assert_eq!(first, of_relay.iter().map(|e| e.id).collect::<Vec<_>>());
        let store = bench.store.clone();
        assert_eq!(receipts_in_order(bench).len(), 5);
        for event in &of_relay {
            assert!(store.contains(&event.id).unwrap());
        }
    }

    #[test]
    fn 保存したイベントの分だけ_接続元の使用量に残す() {
        let limits = Limits {
            write_cost_per_sec_per_ip: 1,
            write_cost_burst_per_ip: 1000,
            ..Limits::default()
        };
        let now = tokio::time::Instant::now();
        let limits = Arc::new(UsageLimits::per_source(&limits, usize::MAX));
        let quota = Quota::new(Arc::new(Usage::new(limits, now)), None);
        let bench = bench(8 * 1024 * 1024, 4096);
        let event = note(1, "a".to_owned());
        for _ in 0..100 {
            let mut incoming = incoming_event(&bench.budget, 0, 1, event.clone());
            let cost = StorageCost::of(&event, incoming.live.body.json());
            assert_eq!(cost.units, 8);
            let Submitter::Client { charge, .. } = &mut incoming.submitter else {
                panic!("利用者のイベントのはず");
            };
            *charge = quota.charge(cost, None, now).unwrap();
            bench.tasks.send(incoming.into()).unwrap();
        }
        assert_eq!(receipts_in_order(bench).len(), 100);
        let mut left = 0;
        let another = StorageCost::of(&event, b"");
        while let Ok(charge) = quota.charge(another, None, now) {
            charge.keep();
            left += another.units;
        }
        assert_eq!(left, 1000 - 8);
    }

    #[test]
    fn 書き込みのたびに残量を測り_少なくなれば共有の値に反映する() {
        let bench = bench(1024 * 1024, 4096);
        let free_space = bench.writer.free_space.clone();
        for n in 0..40 {
            bench.send(0, 1, note(n, "x".repeat(20_000)));
        }
        assert_eq!(free_space.if_scarce(), None);
        let (results, _dir) = bench.run_to_end();
        assert!(results.contains(&WriteResult::Decided(WriteOutcome::Full)));
        let left = free_space.if_scarce().unwrap().left;
        assert!(left < 150_000, "{left}");
    }

    fn ban(moderation: &Moderation, decision: Decision, banned: Banned) {
        let changed = moderation.change(|state| match banned {
            Banned::Event(id) => state.events.decide(decision, id, String::new()),
            Banned::Author(pubkey) => state.pubkeys.decide(decision, pubkey, String::new()),
        });
        changed.unwrap();
    }

    fn note_by(seed: u64, content: &str) -> Event {
        SigningKey::from_seed(seed).sign_event(1, 1, vec![], content)
    }

    #[test]
    fn 消去の依頼には_消し終える前でも_見えなくなった時点で応答する() {
        let running = bench(8 * 1024 * 1024, 4096).start();
        let events = [note_by(1, "a"), note_by(1, "b"), note_by(2, "c")];
        for event in &events {
            store_before_it_expires(&running.store, event);
        }
        let eraser = Eraser::new(running.tasks.clone());
        let store = running.store.clone();
        let stored = || {
            events
                .each_ref()
                .map(|event| store.contains(&event.id).unwrap())
        };
        let event = Banned::Event(events[2].id.into());
        ban(&running.moderation, Decision::Ban, event);
        assert_eq!(eraser.erase(event), Ok(()));
        assert_eq!(stored(), [true, true, false]);
        let author = Banned::Author(events[0].pubkey.into());
        ban(&running.moderation, Decision::Ban, author);
        assert_eq!(eraser.erase(author), Ok(()));
        assert_eq!(stored(), [false; 3]);
        assert!(events.iter().all(|event| is_removed_in_time(&store, event)));
        drop(eraser);
        running.close();
    }

    #[test]
    fn 依頼が届くまでに禁止が取り消されていれば_消さない() {
        let running = bench(8 * 1024 * 1024, 4096).start();
        let event = note_by(1, "a");
        store_before_it_expires(&running.store, &event);
        let eraser = Eraser::new(running.tasks.clone());
        let id = Banned::Event(event.id.into());
        let author = Banned::Author(event.pubkey.into());
        for banned in [id, author] {
            ban(&running.moderation, Decision::Ban, banned);
            ban(&running.moderation, Decision::Unban, banned);
            assert_eq!(eraser.erase(banned), Ok(()));
        }
        assert!(running.store.contains(&event.id).unwrap());
        drop(eraser);
        running.close();
    }

    #[test]
    fn 許可したイベントは_投稿した公開鍵を禁止しても残す() {
        let running = bench(8 * 1024 * 1024, 4096).start();
        let (allowed, other) = (note_by(1, "a"), note_by(1, "b"));
        for event in [&allowed, &other] {
            store_before_it_expires(&running.store, event);
        }
        let id = Banned::Event(allowed.id.into());
        let author = Banned::Author(allowed.pubkey.into());
        ban(&running.moderation, Decision::Allow, id);
        ban(&running.moderation, Decision::Ban, author);
        let eraser = Eraser::new(running.tasks.clone());
        assert_eq!(eraser.erase(author), Ok(()));
        assert!(running.store.contains(&allowed.id).unwrap());
        assert!(!running.store.contains(&other.id).unwrap());
        drop(eraser);
        running.close();
    }

    #[test]
    fn 受け付けた後に禁止された人のグループの操作は_判定する前に拒否し_状態を変えない() {
        let mut bench = bench(8 * 1024 * 1024, 4096);
        let settings = Groups {
            creators: Creators::Anyone,
            ..Groups::default()
        };
        let live = Arc::new(LiveGroups::new(Registry::new(settings, [])));
        let (publisher, thread) = Publisher::new(PublisherParts {
            key: SigningKey::from_seed(9),
            store: bench.store.clone(),
            clock: Clock::of_system(),
            event_budget: bench.budget.clone(),
            send_memory: MemoryTotal::default(),
            writer: bench.tasks.clone(),
        });
        bench.writer = bench.writer.with_groups(Some(GroupKeeper::new(
            Arc::clone(&live),
            SigningKey::from_seed(9),
            publisher.for_states(),
            MemoryTotal::default(),
        )));
        let in_group = |seed: u64, kind: u16, group: &str| {
            let tags = vec![vec!["h".to_owned(), group.to_owned()]];
            SigningKey::from_seed(seed).sign_event(unix_now(), kind, tags, "")
        };
        let events = [
            in_group(1, KIND_CREATE_GROUP, "a"),
            in_group(2, KIND_CREATE_GROUP, "b"),
            in_group(2, KIND_JOIN_REQUEST, "a"),
            in_group(3, KIND_JOIN_REQUEST, "a"),
        ];
        for event in &events {
            bench.send(0, 1, event.clone());
        }
        let banned = events[1].pubkey;
        ban(
            &bench.moderation,
            Decision::Ban,
            Banned::Author(banned.into()),
        );
        drop((publisher, thread));
        let (results, _dir) = bench.run_to_end();
        let refused = WriteResult::Refused(EventRefusal::PubkeyBanned);
        assert_eq!(results, [STORED, refused, refused, STORED]);
        let registry = live.settled();
        let group = registry.group("a").unwrap();
        assert!(group.is_member(&events[3].pubkey) && !group.is_member(&banned));
        assert!(registry.group("b").is_none());
    }

    #[test]
    fn 受け付けた後に禁止されたイベントは_書き込まずに拒否を返す() {
        let bench = bench(8 * 1024 * 1024, 4096);
        let events = [
            note_by(1, "a"),
            note_by(2, "b"),
            note_by(3, "c"),
            note_by(2, "d"),
        ];
        for event in &events {
            bench.send(0, 1, event.clone());
        }
        ban(
            &bench.moderation,
            Decision::Ban,
            Banned::Author(events[1].pubkey.into()),
        );
        ban(
            &bench.moderation,
            Decision::Ban,
            Banned::Event(events[0].id.into()),
        );
        let mut of_relay = incoming_event(&bench.budget, 0, 1, note_by(2, "e"));
        of_relay.submitter = Submitter::Relay;
        let id_of_relay = of_relay.live.event.id;
        bench.tasks.send(of_relay.into()).unwrap();
        let (store, metrics) = (bench.store.clone(), bench.metrics.clone());
        let (results, _dir) = bench.run_to_end();
        assert_eq!(
            results,
            [
                WriteResult::Refused(EventRefusal::EventBanned),
                WriteResult::Refused(EventRefusal::PubkeyBanned),
                STORED,
                WriteResult::Refused(EventRefusal::PubkeyBanned),
            ]
        );
        let stored = events.map(|event| store.contains(&event.id).unwrap());
        assert_eq!(stored, [false, false, true, false]);
        assert!(store.contains(&id_of_relay).unwrap());
        let totals = metrics.totals();
        let refused = |reason: RefusalReason| totals.refused_events[reason as usize];
        assert_eq!(refused(RefusalReason::EventBanned), 1);
        assert_eq!(refused(RefusalReason::PubkeyBanned), 2);
        assert_eq!(totals.writes_decided, [5]);
    }

    #[test]
    fn 書き込みの結果は_拒否したイベントを飛ばさずに_届いた順に対応させる() {
        let refused = Some(EventRefusal::EventBanned);
        let refusal = WriteResult::Refused(EventRefusal::EventBanned);
        for (refusals, written, expected) in [
            (vec![], vec![], vec![]),
            (vec![refused, refused], vec![], vec![refusal, refusal]),
            (
                vec![None, refused, None, refused, None],
                vec![STORED, DUPLICATE],
                vec![STORED, refusal, DUPLICATE, refusal],
            ),
            (
                vec![refused, None, None],
                vec![WriteResult::Failed],
                vec![refusal, WriteResult::Failed],
            ),
        ] {
            assert_eq!(in_order_of_arrival(refusals, written), expected);
        }
    }

    #[test]
    fn 期限切れのイベントを_起動した直後に消す() {
        let bench = bench(8 * 1024 * 1024, 64);
        let expired = expired_note();
        store_before_it_expires(&bench.store, &expired);
        assert!(bench.store.contains(&expired.id).unwrap());
        let running = bench.start();
        assert!(is_removed_in_time(&running.store, &expired));
        assert!(running.close().0.is_empty());
    }
}
