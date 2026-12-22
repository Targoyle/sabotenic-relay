use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use sabotenic_store::{Result, Store, StoreError, WriteOutcome};
use tokio::sync::{OwnedSemaphorePermit, mpsc};

use crate::clock::unix_now;
use crate::flow::{Delivery, Inbox, IncomingEvent, LiveEvent, Receipt, WriteResult};

const SWEEP_CHUNK_EVENTS: usize = 256;

#[derive(Debug, Clone, Copy)]
pub struct WriterOptions {
    pub batch_max: usize,
    pub sweep_interval: Duration,
    pub commits_may_be_unsynced: bool,
}

pub struct Writer {
    store: Store,
    options: WriterOptions,
    incoming: Receiver<IncomingEvent>,
    inboxes: Vec<mpsc::Sender<Inbox>>,
    is_failing: bool,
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
            is_failing: false,
        }
    }

    pub fn run(mut self) {
        let mut next_sweep = Instant::now();
        loop {
            let wait = next_sweep.saturating_duration_since(Instant::now());
            match self.incoming.recv_timeout(wait) {
                Ok(first) => {
                    let mut batch = vec![first];
                    batch.extend(self.incoming.try_iter().take(self.options.batch_max - 1));
                    self.write(batch);
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            if Instant::now() >= next_sweep && self.sweep_chunk() == Sweep::Finished {
                self.sync_deferred_commits();
                next_sweep = Instant::now() + self.options.sweep_interval;
            }
        }
        self.sync_deferred_commits();
    }

    fn write(&mut self, batch: Vec<IncomingEvent>) {
        let results = self.store_batch(&batch, unix_now());
        let mut receipts: Vec<Vec<Receipt>> = self.inboxes.iter().map(|_| Vec::new()).collect();
        let mut events: Vec<LiveEvent> = Vec::new();
        let mut budget: Option<OwnedSemaphorePermit> = None;
        for (incoming, result) in batch.into_iter().zip(results) {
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

    fn store_batch(&mut self, batch: &[IncomingEvent], now: u64) -> Vec<WriteResult> {
        match write_events(&self.store, batch, now) {
            Ok(outcomes) => {
                self.note_success();
                outcomes.into_iter().map(WriteResult::Decided).collect()
            }
            Err(error) if batch.len() > 1 && may_be_caused_by_one_event(&error) => batch
                .iter()
                .map(|incoming| self.store_alone(incoming, now))
                .collect(),
            Err(error) => {
                self.note_failure(&error);
                batch.iter().map(|_| WriteResult::Failed).collect()
            }
        }
    }

    fn store_alone(&mut self, incoming: &IncomingEvent, now: u64) -> WriteResult {
        match write_events(&self.store, std::slice::from_ref(incoming), now) {
            Ok(outcomes) => {
                self.note_success();
                outcomes.first().map_or(WriteResult::Failed, |outcome| {
                    WriteResult::Decided(*outcome)
                })
            }
            Err(error) => {
                self.note_failure(&error);
                WriteResult::Failed
            }
        }
    }

    fn sweep_chunk(&mut self) -> Sweep {
        match self.store.sweep_expired(unix_now(), SWEEP_CHUNK_EVENTS) {
            Ok(removed) => {
                if removed > 0 {
                    tracing::debug!(removed, "期限切れのイベントを消した");
                }
                if removed < SWEEP_CHUNK_EVENTS {
                    Sweep::Finished
                } else {
                    Sweep::MayHaveMore
                }
            }
            Err(error) => {
                tracing::error!(%error, "期限切れのイベントの掃除に失敗した");
                Sweep::Finished
            }
        }
    }

    fn sync_deferred_commits(&self) {
        if self.options.commits_may_be_unsynced
            && let Err(error) = self.store.sync()
        {
            tracing::error!(%error, "書き込みをディスクに届けられなかった");
        }
    }

    fn note_success(&mut self) {
        if std::mem::replace(&mut self.is_failing, false) {
            tracing::info!("イベントを保存できるようになった");
        }
    }

    fn note_failure(&mut self, error: &StoreError) {
        if !std::mem::replace(&mut self.is_failing, true) {
            tracing::error!(%error, "イベントを保存できない");
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sweep {
    MayHaveMore,
    Finished,
}

fn write_events(store: &Store, batch: &[IncomingEvent], now: u64) -> Result<Vec<WriteOutcome>> {
    let items = batch
        .iter()
        .map(|incoming| (&incoming.live.event, incoming.live.body.json()));
    store.write_batch(items, now)
}

fn may_be_caused_by_one_event(error: &StoreError) -> bool {
    matches!(
        error,
        StoreError::MapFull | StoreError::TooLarge | StoreError::Corrupt(_)
    )
}

#[cfg(test)]
mod tests {
    use sabotenic_proto::Event;
    use sabotenic_proto::signing::SigningKey;

    use super::*;
    use crate::flow::{EventBody, EventBudget};
    use crate::test_support::{TemporaryDir, temporary_store};

    struct Bench {
        store: Store,
        _dir: TemporaryDir,
        budget: EventBudget,
        inboxes: Vec<mpsc::Receiver<Inbox>>,
        writer: Writer,
        incoming: std::sync::mpsc::Sender<IncomingEvent>,
    }

    fn bench(map_size: usize) -> Bench {
        let (store, dir) = temporary_store(map_size);
        let (incoming, receiver) = std::sync::mpsc::channel();
        let (senders, inboxes) = (0..2).map(|_| mpsc::channel(16)).unzip();
        let options = WriterOptions {
            batch_max: 16,
            sweep_interval: Duration::from_secs(60),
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
                body: EventBody::from_json(json),
            };
            let incoming = IncomingEvent {
                worker,
                conn,
                budget: self.budget.try_reserve(&live).unwrap(),
                live,
            };
            self.incoming.send(incoming).unwrap();
        }
    }

    fn note(created_at: u64, content: String) -> Event {
        SigningKey::from_seed(7).sign_event(created_at, 1, vec![], content)
    }

    #[test]
    fn 残っている依頼を書き終えてから止まり_結果は元のワーカーへ_イベントは全員へ届く() {
        let bench = bench(8 * 1024 * 1024);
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
        let mut bench = bench(1024 * 1024);
        let small = note(1, "small".to_owned());
        let huge = note(2, "x".repeat(4 * 1024 * 1024));
        bench.send(0, 1, small.clone());
        bench.send(0, 2, huge.clone());
        let batch: Vec<_> = bench.writer.incoming.try_iter().collect();
        let results = bench.writer.store_batch(&batch, 100);
        assert_eq!(
            results,
            [
                WriteResult::Decided(WriteOutcome::Stored),
                WriteResult::Failed
            ]
        );
        assert!(bench.store.contains(&small.id).unwrap());
        assert!(!bench.store.contains(&huge.id).unwrap());
    }

    #[test]
    fn 期限切れのイベントを_起動した直後に消す() {
        let bench = bench(8 * 1024 * 1024);
        let tags = vec![vec!["expiration".to_owned(), "1000".to_owned()]];
        let event = SigningKey::from_seed(7).sign_event(1, 1, tags, "");
        let mut json = Vec::new();
        event.write_json(&mut json);
        bench.store.write_batch([(&event, &json[..])], 999).unwrap();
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
