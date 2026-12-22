use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use sabotenic_store::{Cleaned, Store, WriteOutcome};
use tokio::sync::{OwnedSemaphorePermit, mpsc};

use crate::clock::unix_now;
use crate::flow::{Delivery, Inbox, IncomingEvent, LiveEvent, Receipt, WriteResult};

const MAX_WAITING_EVENTS: usize = 1024;

#[derive(Debug, Clone, Copy)]
pub struct WriterOptions {
    pub budget: usize,
    pub clean_up_interval: Duration,
    pub commits_may_be_unsynced: bool,
}

pub struct Writer {
    store: Store,
    options: WriterOptions,
    incoming: Receiver<IncomingEvent>,
    inboxes: Vec<mpsc::Sender<Inbox>>,
    waiting: VecDeque<IncomingEvent>,
    is_refusing: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Backlog {
    Remains,
    Cleared,
}

impl Writer {
    pub fn new(
        store: Store,
        options: WriterOptions,
        incoming: Receiver<IncomingEvent>,
        inboxes: Vec<mpsc::Sender<Inbox>>,
    ) -> Self {
        Self {
            store,
            options,
            incoming,
            inboxes,
            waiting: VecDeque::new(),
            is_refusing: false,
        }
    }

    pub fn run(mut self) {
        let mut next_clean_up = Instant::now();
        loop {
            if self.waiting.is_empty() {
                let wait = next_clean_up.saturating_duration_since(Instant::now());
                match self.incoming.recv_timeout(wait) {
                    Ok(first) => self.waiting.push_back(first),
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
            let after_writing = self.write_waiting(unix_now());
            if after_writing == Backlog::Remains || Instant::now() >= next_clean_up {
                next_clean_up = match self.clean_up(unix_now()) {
                    Backlog::Remains => Instant::now(),
                    Backlog::Cleared => {
                        self.sync_deferred_commits();
                        Instant::now() + self.options.clean_up_interval
                    }
                };
            }
        }
        self.sync_deferred_commits();
    }

    fn write_waiting(&mut self, now: u64) -> Backlog {
        let room = MAX_WAITING_EVENTS.saturating_sub(self.waiting.len());
        self.waiting.extend(self.incoming.try_iter().take(room));
        if self.waiting.is_empty() {
            return Backlog::Cleared;
        }
        let items = self
            .waiting
            .iter()
            .map(|incoming| (&incoming.live.event, incoming.live.body.json()));
        let (results, backlog) = match self.store.write_batch(items, now, self.options.budget) {
            Ok(written) => {
                self.note_outcomes(&written.outcomes);
                let results = written
                    .outcomes
                    .into_iter()
                    .map(WriteResult::Decided)
                    .collect();
                (results, self.backlog_after(written.cleaned))
            }
            Err(error) => {
                tracing::error!(%error, "イベントを保存できない");
                (vec![WriteResult::Failed], Backlog::Cleared)
            }
        };
        self.announce(results);
        backlog
    }

    fn announce(&mut self, results: Vec<WriteResult>) {
        let mut receipts: Vec<Vec<Receipt>> = self.inboxes.iter().map(|_| Vec::new()).collect();
        let mut events: Vec<LiveEvent> = Vec::new();
        let mut budget: Option<OwnedSemaphorePermit> = None;
        let decided = results.len().min(self.waiting.len());
        for (incoming, result) in self.waiting.drain(..decided).zip(results) {
            if let Some(receipts) = receipts.get_mut(incoming.worker) {
                receipts.push(Receipt {
                    conn: incoming.conn,
                    event_id: incoming.live.event.id,
                    result,
                });
            }
            if matches!(result, WriteResult::Decided(outcome) if outcome.should_broadcast()) {
                events.push(incoming.live);
                match &mut budget {
                    Some(budget) => budget.merge(incoming.budget),
                    None => budget = Some(incoming.budget),
                }
            }
        }
        let delivery = budget.map(|budget| Delivery::new(events, budget));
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

    fn clean_up(&self, now: u64) -> Backlog {
        match self.store.clean_up(now, self.options.budget) {
            Ok(cleaned) => self.backlog_after(cleaned),
            Err(error) => {
                tracing::error!(%error, "消すと決めたイベントの片付けに失敗した");
                Backlog::Cleared
            }
        }
    }

    fn backlog_after(&self, cleaned: Cleaned) -> Backlog {
        if cleaned.removed > 0 {
            tracing::debug!(removed = cleaned.removed, "イベントを消し終えた");
        }
        if cleaned.damaged > 0 {
            tracing::error!(
                damaged = cleaned.damaged,
                "壊れていて、決まった形では消せない項目があった"
            );
        }
        if cleaned.has_backlog {
            Backlog::Remains
        } else {
            Backlog::Cleared
        }
    }

    fn sync_deferred_commits(&self) {
        if self.options.commits_may_be_unsynced
            && let Err(error) = self.store.sync()
        {
            tracing::error!(%error, "書き込みをディスクに届けられなかった");
        }
    }

    fn note_outcomes(&mut self, outcomes: &[WriteOutcome]) {
        let is_refusing = if outcomes.contains(&WriteOutcome::Full) {
            true
        } else if outcomes.iter().any(|outcome| outcome.is_stored()) {
            false
        } else {
            return;
        };
        match (self.is_refusing, is_refusing) {
            (false, true) => tracing::error!("残りの容量が足りないので、新しいイベントを断る"),
            (true, false) => tracing::info!("イベントを保存できるようになった"),
            _ => {}
        }
        self.is_refusing = is_refusing;
    }
}

#[cfg(test)]
mod tests {
    use sabotenic_proto::Event;
    use sabotenic_proto::signing::SigningKey;

    use super::*;
    use crate::flow::{EventBody, EventBudget};
    use crate::memory::MemoryTotal;
    use crate::test_support::{TemporaryDir, temporary_store};

    struct Bench {
        store: Store,
        _dir: TemporaryDir,
        budget: EventBudget,
        inboxes: Vec<mpsc::Receiver<Inbox>>,
        writer: Writer,
        incoming: std::sync::mpsc::Sender<IncomingEvent>,
    }

    fn bench(map_size: usize, budget: usize) -> Bench {
        let (store, dir) = temporary_store(map_size);
        let (incoming, receiver) = std::sync::mpsc::channel();
        let (senders, inboxes) = (0..2).map(|_| mpsc::channel(16)).unzip();
        let options = WriterOptions {
            budget,
            clean_up_interval: Duration::from_secs(60),
            commits_may_be_unsynced: false,
        };
        Bench {
            writer: Writer::new(store.clone(), options, receiver, senders),
            store,
            _dir: dir,
            budget: EventBudget::new(64 * 1024 * 1024),
            inboxes,
            incoming,
        }
    }

    impl Bench {
        fn send(&self, worker: usize, conn: u64, event: Event) {
            let mut json = Vec::new();
            event.write_json(&mut json);
            let live = LiveEvent {
                event,
                body: EventBody::from_json(json, &MemoryTotal::default()),
            };
            let incoming = IncomingEvent {
                worker,
                conn,
                budget: self.budget.try_reserve(&live).unwrap(),
                live,
            };
            self.incoming.send(incoming).unwrap();
        }

        fn run_to_end(self) -> (Vec<WriteResult>, TemporaryDir) {
            let Self {
                writer,
                incoming,
                mut inboxes,
                _dir,
                ..
            } = self;
            drop(incoming);
            let writer = std::thread::spawn(move || writer.run());
            let mut others = inboxes.pop().unwrap();
            let other = std::thread::spawn(move || while others.blocking_recv().is_some() {});
            let mut results = Vec::new();
            while let Some(message) = inboxes[0].blocking_recv() {
                if let Inbox::Written { receipts, .. } = message {
                    results.extend(receipts.iter().map(|receipt| receipt.result));
                }
            }
            writer.join().unwrap();
            other.join().unwrap();
            (results, _dir)
        }
    }

    fn note(created_at: u64, content: String) -> Event {
        SigningKey::from_seed(7).sign_event(created_at, 1, vec![], content)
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
            incoming,
            mut inboxes,
            _dir,
            ..
        } = bench;
        drop(incoming);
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
    fn 入りきらない一件は_同じまとまりのほかのイベントを道連れにしない() {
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
    fn 手間の上限で切り上げた残りも_順番どおりに書く() {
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
    fn 多くのイベントを指す削除の依頼は_書き込みの合間に少しずつ片付く() {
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
    fn 期限切れのイベントを_起動した直後に消す() {
        let bench = bench(8 * 1024 * 1024, 64);
        let tags = vec![vec!["expiration".to_owned(), "1000".to_owned()]];
        let event = SigningKey::from_seed(7).sign_event(1, 1, tags, "");
        let mut json = Vec::new();
        event.write_json(&mut json);
        let written = bench.store.write_batch([(&event, &json[..])], 999, 64);
        assert_eq!(written.unwrap().outcomes, [WriteOutcome::Stored]);
        assert!(bench.store.contains(&event.id).unwrap());
        let Bench {
            store,
            writer,
            incoming,
            _dir,
            ..
        } = bench;
        let writer = std::thread::spawn(move || writer.run());
        let deadline = Instant::now() + Duration::from_secs(10);
        while store.contains(&event.id).unwrap() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!store.contains(&event.id).unwrap());
        drop(incoming);
        writer.join().unwrap();
    }
}
