use std::collections::VecDeque;
use std::sync::Arc;

use bytes::Bytes;
use sabotenic_proto::{
    ClientMessage, Event, Filter, KindClass, RelayMessage, Request, SubscriptionId, classify,
};
use sabotenic_store::WriteOutcome;
use sabotenic_ws::{CloseCode, encode_close, encode_ping, encode_pong};
use tokio::time::Instant;

use crate::clock::unix_now;
use crate::config::Limits;
use crate::flow::{ConnId, EventBody, LiveEvent, Receipt, WriteResult};
use crate::outbox::Outbox;
use crate::policy;
use crate::query::{CountQuery, QueryJob, Slice, SliceEnd, StoredQuery, Work};
use crate::rate::{RateLimit, TokenBucket};
use crate::worker::{SubKey, Worker};

const RECEIPT_BYTES_ESTIMATE: usize = 256;
const HELD_EVENT_OVERHEAD_BYTES: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Open,
    Closing,
    Abandoned,
}

#[derive(Debug)]
struct Subscription {
    id: SubscriptionId,
    serial: u64,
    event_prefix: Box<[u8]>,
    filter_values: usize,
    held_until_eose: Option<Vec<Bytes>>,
}

#[derive(Debug)]
pub enum Submission {
    Write(LiveEvent),
    Broadcast(LiveEvent),
}

#[derive(Debug)]
pub struct Session {
    conn: ConnId,
    limits: Arc<Limits>,
    query_slice_bytes: usize,
    outbox: Outbox,
    subscriptions: Vec<Option<Subscription>>,
    next_serial: u64,
    waiting_jobs: VecDeque<QueryJob>,
    slice_in_flight: bool,
    pending_counts: usize,
    filter_values: usize,
    held_bytes: usize,
    receipts_expected: usize,
    event_rate: TokenBucket,
    req_rate: TokenBucket,
    phase: Phase,
}

impl Session {
    pub fn new(conn: ConnId, limits: Arc<Limits>, query_slice_bytes: usize) -> Self {
        let now = Instant::now();
        let event_rate = RateLimit {
            per_sec: limits.event_rate_per_sec,
            burst: limits.event_burst,
        };
        let req_rate = RateLimit {
            per_sec: limits.req_rate_per_sec,
            burst: limits.req_burst,
        };
        Self {
            conn,
            limits,
            query_slice_bytes,
            outbox: Outbox::default(),
            subscriptions: Vec::new(),
            next_serial: 0,
            waiting_jobs: VecDeque::new(),
            slice_in_flight: false,
            pending_counts: 0,
            filter_values: 0,
            held_bytes: 0,
            receipts_expected: 0,
            event_rate: TokenBucket::new(event_rate, now),
            req_rate: TokenBucket::new(req_rate, now),
            phase: Phase::Open,
        }
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn outbox_mut(&mut self) -> &mut Outbox {
        &mut self.outbox
    }

    pub fn is_waiting_for_receipts(&self) -> bool {
        self.receipts_expected > 0
    }

    pub fn has_room_for_replies(&self) -> bool {
        let expected = self
            .receipts_expected
            .saturating_mul(RECEIPT_BYTES_ESTIMATE);
        self.outbox.live_bytes().saturating_add(expected) < self.limits.send_buffer_bytes / 2
    }

    pub fn take_job_if_ready(&mut self) -> Option<QueryJob> {
        if self.slice_in_flight || self.outbox.len() >= self.query_slice_bytes {
            return None;
        }
        let job = self.waiting_jobs.pop_front()?;
        self.slice_in_flight = true;
        Some(job)
    }

    pub fn on_text(&mut self, worker: &Worker, text: &str) -> Option<Submission> {
        match ClientMessage::parse_str(text, worker.message_limits()) {
            Ok(ClientMessage::Event(event)) => return self.on_event(worker, event),
            Ok(ClientMessage::Req(request)) => self.on_req(worker, request),
            Ok(ClientMessage::Count(request)) => self.on_count(worker, request),
            Ok(ClientMessage::Close(id)) => self.end_subscription(worker, &id),
            Ok(ClientMessage::Auth(event)) => {
                self.reply_ok(&event, false, "error: authentication is not supported");
            }
            Err(error) => {
                if let Some(id) = policy::subscription_ended_by(&error, text) {
                    self.end_subscription(worker, id);
                }
                self.outbox.push_text(|out| error.write_reply(out));
            }
        }
        None
    }

    pub fn on_unsupported_data(&mut self) {
        self.outbox.push_message(RelayMessage::Notice {
            message: "invalid: only text messages are supported",
        });
    }

    pub fn on_ping(&mut self, payload: &[u8]) {
        self.outbox.push_frame(|out| {
            let _ = encode_pong(out, payload);
        });
    }

    pub fn send_ping(&mut self) {
        self.outbox.push_frame(|out| {
            let _ = encode_ping(out, b"");
        });
    }

    fn on_event(&mut self, worker: &Worker, event: Event) -> Option<Submission> {
        if !self.event_rate.take(Instant::now()) {
            self.reply_ok(&event, false, "rate-limited: too many events");
            return None;
        }
        if let Some(reason) = policy::refuse_event(&self.limits, &event, unix_now()) {
            self.reply_ok(&event, false, reason);
            return None;
        }
        let mut json = Vec::new();
        if let Err(error) = policy::write_json_if_id_matches(&event, &mut json) {
            self.reply_ok(&event, false, &format!("invalid: {error}"));
            return None;
        }
        match worker.store().contains(&event.id) {
            Ok(false) => {}
            Ok(true) => {
                self.reply_outcome(&event.id, WriteResult::Decided(WriteOutcome::Duplicate));
                return None;
            }
            Err(error) => {
                tracing::error!(%error, "保存済みかを調べられなかった");
                self.reply_outcome(&event.id, WriteResult::Failed);
                return None;
            }
        }
        if let Err(error) = policy::verify_signature_after_id(&event) {
            self.reply_ok(&event, false, &format!("invalid: {error}"));
            return None;
        }

        let body = EventBody::from_json(json);
        if classify(event.kind) == KindClass::Ephemeral {
            self.reply_outcome(&event.id, WriteResult::Decided(WriteOutcome::Ephemeral));
            return Some(Submission::Broadcast(LiveEvent { event, body }));
        }
        self.receipts_expected += 1;
        Some(Submission::Write(LiveEvent { event, body }))
    }

    pub fn on_receipt(&mut self, receipt: &Receipt) {
        self.receipts_expected = self.receipts_expected.saturating_sub(1);
        if self.phase == Phase::Open {
            self.reply_outcome(&receipt.event_id, receipt.result);
        }
    }

    fn reply_ok(&mut self, event: &Event, accepted: bool, message: &str) {
        self.outbox.push_message(RelayMessage::Ok {
            event_id: &event.id,
            accepted,
            message,
        });
    }

    fn reply_outcome(&mut self, event_id: &sabotenic_proto::Id, result: WriteResult) {
        let (accepted, message) = match result {
            WriteResult::Decided(outcome) => match outcome {
                WriteOutcome::Stored | WriteOutcome::Replaced | WriteOutcome::Ephemeral => {
                    (true, "")
                }
                WriteOutcome::Duplicate => (true, "duplicate: already have this event"),
                WriteOutcome::Superseded => (
                    false,
                    "duplicate: a newer version of this event is already stored",
                ),
                WriteOutcome::Deleted => (false, "blocked: this event was deleted by its author"),
                WriteOutcome::Expired => (false, "invalid: event has expired"),
            },
            WriteResult::Failed => (false, "error: could not store the event"),
        };
        self.outbox.push_message(RelayMessage::Ok {
            event_id,
            accepted,
            message,
        });
    }

    fn on_req(&mut self, worker: &Worker, request: Request) {
        self.end_subscription(worker, &request.id);
        let Request {
            id, mut filters, ..
        } = match self.admit_request(request) {
            Ok(request) => request,
            Err((id, reason)) => return self.reply_closed(&id, &reason),
        };
        policy::clamp_limits(&self.limits, &mut filters);
        let filter_values = policy::count_values(&filters);
        let mut event_prefix = Vec::new();
        RelayMessage::write_event_prefix(id.as_str(), &mut event_prefix);
        let event_prefix = event_prefix.into_boxed_slice();
        let serial = self.next_serial;
        self.next_serial += 1;

        let slot = self.free_slot();
        worker.subscribe(self.key(slot), &filters);
        let stored = StoredQuery::new(serial, event_prefix.clone(), filters, unix_now());
        self.filter_values += filter_values;
        let subscription = Subscription {
            id,
            serial,
            event_prefix,
            filter_values,
            held_until_eose: Some(Vec::new()),
        };
        if let Some(place) = self.subscriptions.get_mut(slot) {
            *place = Some(subscription);
        }
        if stored.is_done() {
            self.finish_stored_events(slot);
        } else {
            self.waiting_jobs.push_back(QueryJob {
                worker: worker.index(),
                conn: self.conn,
                work: Work::Stored(stored),
            });
        }
    }

    fn on_count(&mut self, worker: &Worker, request: Request) {
        let Request { id, filters, .. } = match self.admit_request(request) {
            Ok(request) => request,
            Err((id, reason)) => return self.reply_closed(&id, &reason),
        };
        let filter_values = policy::count_values(&filters);
        self.filter_values += filter_values;
        self.pending_counts += 1;
        self.waiting_jobs.push_back(QueryJob {
            worker: worker.index(),
            conn: self.conn,
            work: Work::Count(CountQuery::new(id, filter_values, filters, unix_now())),
        });
    }

    fn admit_request(&mut self, request: Request) -> Result<Request, (SubscriptionId, String)> {
        let reason = if !self.req_rate.take(Instant::now()) {
            Some("rate-limited: too many requests".to_owned())
        } else if let Some(reason) = policy::refuse_request(&self.limits, &request) {
            Some(reason)
        } else {
            self.refuse_for_open_work(&request.filters)
        };
        match reason {
            Some(reason) => Err((request.id, reason)),
            None => Ok(request),
        }
    }

    fn refuse_for_open_work(&self, filters: &[Filter]) -> Option<String> {
        let max_open = self.limits.max_subscriptions;
        if self.subscriptions.iter().flatten().count() + self.pending_counts >= max_open {
            return Some(format!(
                "error: too many open subscriptions (at most {max_open})"
            ));
        }
        let max_values = self.limits.max_filter_values_per_connection;
        if self.filter_values + policy::count_values(filters) > max_values {
            return Some(format!(
                "error: too many filter values in open subscriptions (at most {max_values})"
            ));
        }
        None
    }

    fn reply_closed(&mut self, id: &SubscriptionId, reason: &str) {
        self.outbox.push_message(RelayMessage::Closed {
            subscription_id: id.as_str(),
            message: reason,
        });
    }

    fn key(&self, slot: usize) -> SubKey {
        SubKey {
            conn: self.conn,
            slot,
        }
    }

    fn free_slot(&mut self) -> usize {
        match self.subscriptions.iter().position(Option::is_none) {
            Some(slot) => slot,
            None => {
                self.subscriptions.push(None);
                self.subscriptions.len() - 1
            }
        }
    }

    fn end_subscription(&mut self, worker: &Worker, id: &SubscriptionId) {
        let found = self
            .subscriptions
            .iter()
            .position(|place| place.as_ref().is_some_and(|open| open.id == *id));
        if let Some(slot) = found {
            self.end_slot(worker, slot);
        }
    }

    fn end_slot(&mut self, worker: &Worker, slot: usize) -> Option<Subscription> {
        let ended = self.subscriptions.get_mut(slot)?.take()?;
        worker.unsubscribe(self.key(slot));
        self.filter_values -= ended.filter_values;
        self.held_bytes -= ended
            .held_until_eose
            .iter()
            .flatten()
            .map(held_cost)
            .sum::<usize>();
        self.waiting_jobs.retain(|job| {
            !matches!(&job.work, Work::Stored(stored) if stored.subscription_serial == ended.serial)
        });
        Some(ended)
    }

    fn close_slot(&mut self, worker: &Worker, slot: usize, reason: &str) {
        if let Some(ended) = self.end_slot(worker, slot) {
            self.reply_closed(&ended.id, reason);
        }
    }

    pub fn deliver(&mut self, worker: &Worker, slot: usize, body: &EventBody) {
        let Some(Some(subscription)) = self.subscriptions.get_mut(slot) else {
            return;
        };
        let shared = body.end_of_message();
        match &mut subscription.held_until_eose {
            Some(held) => {
                held.push(shared.clone());
                self.held_bytes += held_cost(shared);
                if self.held_bytes > self.limits.send_buffer_bytes / 2 {
                    self.close_slot(
                        worker,
                        slot,
                        "error: too many new events arrived before the stored events were sent",
                    );
                }
            }
            None => {
                self.outbox
                    .push_shared_text(&subscription.event_prefix, shared);
                self.abandon_if_too_slow(worker);
            }
        }
    }

    pub fn on_slice(&mut self, worker: &Worker, slice: Slice) {
        self.slice_in_flight = false;
        if self.phase != Phase::Open {
            return;
        }
        let Slice { job, frames, end } = slice;
        match &job.work {
            Work::Stored(stored) => {
                let serial = stored.subscription_serial;
                let found = self
                    .subscriptions
                    .iter()
                    .position(|place| place.as_ref().is_some_and(|open| open.serial == serial));
                let Some(slot) = found else {
                    return;
                };
                self.outbox.push_query_frames(frames);
                match end {
                    SliceEnd::More => self.waiting_jobs.push_back(job),
                    SliceEnd::Done => {
                        self.finish_stored_events(slot);
                        self.abandon_if_too_slow(worker);
                    }
                    SliceEnd::Failed => {
                        self.close_slot(worker, slot, "error: could not read the stored events");
                    }
                }
            }
            Work::Count(count) => {
                match end {
                    SliceEnd::More => return self.waiting_jobs.push_back(job),
                    SliceEnd::Done => self.outbox.push_message(RelayMessage::Count {
                        subscription_id: count.id.as_str(),
                        count: count.total(),
                        approximate: false,
                    }),
                    SliceEnd::Failed => {
                        self.reply_closed(&count.id, "error: could not count the stored events");
                    }
                }
                self.pending_counts -= 1;
                self.filter_values -= count.filter_values;
            }
        }
    }

    fn finish_stored_events(&mut self, slot: usize) {
        let Some(Some(subscription)) = self.subscriptions.get_mut(slot) else {
            return;
        };
        self.outbox.push_message(RelayMessage::Eose {
            subscription_id: subscription.id.as_str(),
        });
        for held in subscription.held_until_eose.take().into_iter().flatten() {
            self.held_bytes -= held_cost(&held);
            self.outbox
                .push_shared_text(&subscription.event_prefix, &held);
        }
    }

    fn abandon_if_too_slow(&mut self, worker: &Worker) {
        if self.outbox.live_bytes() > self.limits.send_buffer_bytes {
            self.end_everything(worker);
            self.outbox.clear();
            self.phase = Phase::Abandoned;
        }
    }

    pub fn begin_close(&mut self, worker: &Worker, code: Option<CloseCode>, reason: &str) {
        if self.phase != Phase::Open {
            return;
        }
        self.end_everything(worker);
        self.outbox
            .push_frame(|out| encode_close(out, code.map(|code| (code, reason))));
        self.phase = Phase::Closing;
    }

    pub fn end_everything(&mut self, worker: &Worker) {
        for slot in 0..self.subscriptions.len() {
            self.end_slot(worker, slot);
        }
        self.waiting_jobs.clear();
    }
}

fn held_cost(shared: &Bytes) -> usize {
    shared.len() + HELD_EVENT_OVERHEAD_BYTES
}
