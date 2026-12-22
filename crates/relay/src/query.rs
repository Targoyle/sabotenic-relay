use std::ops::ControlFlow;
use std::sync::{Mutex, PoisonError};

use bytes::Bytes;
use sabotenic_proto::{Filter, RelayMessage, SubscriptionId};
use sabotenic_store::{Count, Progress, Query, Store, StoreError};
use sabotenic_ws::{OpCode, encode_header};
use tokio::sync::mpsc;

use crate::flow::{ConnId, Inbox, WorkerIndex};

#[derive(Debug)]
pub struct QueryJob {
    pub worker: WorkerIndex,
    pub conn: ConnId,
    pub work: Work,
}

#[derive(Debug)]
pub enum Work {
    Stored(StoredQuery),
    Count(CountQuery),
}

#[derive(Debug)]
pub struct StoredQuery {
    pub subscription_serial: u64,
    event_prefix: Box<[u8]>,
    query: Query,
}

impl StoredQuery {
    pub fn new(
        subscription_serial: u64,
        event_prefix: Box<[u8]>,
        filters: Vec<Filter>,
        now: u64,
    ) -> Self {
        Self {
            subscription_serial,
            event_prefix,
            query: Query::new(filters, now),
        }
    }

    pub fn is_done(&self) -> bool {
        self.query.is_done()
    }
}

#[derive(Debug)]
pub struct CountQuery {
    pub id: SubscriptionId,
    pub filter_values: usize,
    count: Count,
}

impl CountQuery {
    pub fn new(id: SubscriptionId, filter_values: usize, filters: Vec<Filter>, now: u64) -> Self {
        Self {
            id,
            filter_values,
            count: Count::new(filters, now),
        }
    }

    pub fn total(&self) -> u64 {
        self.count.total()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SliceEnd {
    More,
    Done,
    Failed,
}

#[derive(Debug)]
pub struct Slice {
    pub job: QueryJob,
    pub frames: Bytes,
    pub end: SliceEnd,
}

#[derive(Debug, Clone, Copy)]
pub struct SliceLimits {
    pub budget: usize,
    pub bytes: usize,
}

pub fn run_query_thread(
    store: &Store,
    limits: SliceLimits,
    jobs: &Mutex<mpsc::Receiver<QueryJob>>,
    inboxes: &[mpsc::Sender<Inbox>],
) {
    while let Some(job) = next_job(jobs) {
        let worker = job.worker;
        let slice = run_slice(store, limits, job);
        if let Some(inbox) = inboxes.get(worker) {
            let _ = inbox.blocking_send(Inbox::Slice(Box::new(slice)));
        }
    }
}

fn next_job(jobs: &Mutex<mpsc::Receiver<QueryJob>>) -> Option<QueryJob> {
    jobs.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .blocking_recv()
}

fn run_slice(store: &Store, limits: SliceLimits, mut job: QueryJob) -> Slice {
    let mut frames = Vec::new();
    let progress = match &mut job.work {
        Work::Stored(stored) => {
            let prefix = &stored.event_prefix;
            store.query_step(&mut stored.query, limits.budget, |record| {
                write_event_frame(prefix, record.json(), &mut frames);
                if frames.len() < limits.bytes {
                    ControlFlow::Continue(())
                } else {
                    ControlFlow::Break(())
                }
            })
        }
        Work::Count(count) => store.count_step(&mut count.count, limits.budget),
    };
    let end = match progress {
        Ok(Progress::More) => SliceEnd::More,
        Ok(Progress::Done) => SliceEnd::Done,
        Err(StoreError::Corrupt(reason)) => {
            tracing::error!(reason, "壊れた記録を飛ばして問い合わせを続ける");
            SliceEnd::More
        }
        Err(error) => {
            tracing::error!(%error, "問い合わせに失敗した");
            SliceEnd::Failed
        }
    };
    frames.shrink_to_fit();
    Slice {
        job,
        frames: Bytes::from(frames),
        end,
    }
}

fn write_event_frame(prefix: &[u8], json: &[u8], out: &mut Vec<u8>) {
    let len = prefix.len() + json.len() + RelayMessage::EVENT_SUFFIX.len();
    let header = encode_header(OpCode::Text, len, true);
    out.reserve(header.len() + len);
    out.extend_from_slice(&header);
    out.extend_from_slice(prefix);
    out.extend_from_slice(json);
    out.extend_from_slice(RelayMessage::EVENT_SUFFIX);
}

#[cfg(test)]
mod tests {
    use sabotenic_proto::signing::SigningKey;
    use sabotenic_ws::{Decoder, DecoderConfig, Message, Role};

    use super::*;
    use crate::test_support::{TemporaryDir, temporary_store};

    const EVENTS: u64 = 30;

    fn filled_store() -> (Store, TemporaryDir) {
        let (store, dir) = temporary_store(8 * 1024 * 1024);
        let key = SigningKey::from_seed(1);
        let events: Vec<_> = (0..EVENTS)
            .map(|i| {
                let event = key.sign_event(1000 + i, 1, vec![], format!("note {i}"));
                let mut json = Vec::new();
                event.write_json(&mut json);
                (event, json)
            })
            .collect();
        let items = events.iter().map(|(event, json)| (event, &json[..]));
        let written = store.write_batch(items, 2000, usize::MAX).unwrap();
        assert_eq!(written.outcomes.len(), events.len());
        (store, dir)
    }

    fn stored_job() -> QueryJob {
        let mut prefix = Vec::new();
        RelayMessage::write_event_prefix("s", &mut prefix);
        let stored = StoredQuery::new(1, prefix.into(), vec![Filter::default()], 2000);
        QueryJob {
            worker: 0,
            conn: 0,
            work: Work::Stored(stored),
        }
    }

    fn texts(frames: &[u8]) -> Vec<String> {
        let mut frames = frames.to_vec();
        let mut input = &mut frames[..];
        let mut decoder = Decoder::new(DecoderConfig {
            role: Role::Client,
            ..DecoderConfig::default()
        });
        let mut texts = Vec::new();
        while let Some(message) = decoder.decode(&mut input).unwrap() {
            match message {
                Message::Text(text) => texts.push(text.to_owned()),
                other => panic!("テキストのはず: {other:?}"),
            }
        }
        texts
    }

    fn run_to_end(store: &Store, limits: SliceLimits, mut job: QueryJob) -> (Vec<Slice>, usize) {
        let mut slices = Vec::new();
        loop {
            let slice = run_slice(store, limits, job);
            let (frames, end) = (slice.frames.clone(), slice.end);
            job = slice.job;
            slices.push(Slice {
                job: stored_job(),
                frames,
                end,
            });
            if end == SliceEnd::Done {
                let count = slices.len();
                return (slices, count);
            }
        }
    }

    #[test]
    fn 手間とバイト数のどちらでも区切る() {
        let (store, _dir) = filled_store();
        for limits in [
            SliceLimits {
                budget: 4,
                bytes: usize::MAX,
            },
            SliceLimits {
                budget: usize::MAX,
                bytes: 1000,
            },
        ] {
            let (slices, count) = run_to_end(&store, limits, stored_job());
            assert!(count > 3, "{limits:?} で {count} 回");
            let all: Vec<String> = slices.iter().flat_map(|s| texts(&s.frames)).collect();
            assert_eq!(all.len() as u64, EVENTS);
            assert!(all[0].starts_with(r#"["EVENT","s",{"id":""#));
            assert!(all[0].contains("note 29") && all[0].ends_with("\"}]"));
            assert!(all.last().unwrap().contains("note 0"));
        }
    }

    #[test]
    fn 件数も区切って数える() {
        let (store, _dir) = filled_store();
        let limits = SliceLimits {
            budget: 7,
            bytes: 1,
        };
        let id = SubscriptionId::new("c").unwrap();
        let mut job = QueryJob {
            worker: 0,
            conn: 0,
            work: Work::Count(CountQuery::new(id, 0, vec![Filter::default()], 2000)),
        };
        let mut slices = 0;
        loop {
            let slice = run_slice(&store, limits, job);
            slices += 1;
            assert!(slice.frames.is_empty());
            job = slice.job;
            if slice.end == SliceEnd::Done {
                break;
            }
        }
        assert!(slices > 3);
        assert!(matches!(&job.work, Work::Count(count) if count.total() == EVENTS));
    }
}
