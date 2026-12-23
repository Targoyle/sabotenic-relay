use std::collections::VecDeque;
use std::sync::Arc;

use bytes::Bytes;
use sabotenic_proto::{
    ClientMessage, ErrorReply, Event, Filter, KindClass, RelayMessage, Request, RequestKind,
    SubscriptionId, classify,
};
use sabotenic_store::WriteOutcome;
use sabotenic_subs::estimate_memory;
use sabotenic_ws::{CloseCode, encode_close, encode_ping, encode_pong};
use tokio::time::Instant;

use crate::access_log::{EventResult, QueryVerb, Received};
use crate::clock::unix_now;
use crate::config::Limits;
use crate::flow::{Client, EventBody, LiveEvent, Receipt, WriteResult};
use crate::load::{ConnectionLoad, SourceLoad};
use crate::memory::{MemoryShare, MemoryTotal};
use crate::outbox::Outbox;
use crate::policy::{self, Weight};
use crate::proof_of_work::refuse_too_little_work;
use crate::query::{CountQuery, QueryJob, Slice, SliceEnd, StoredQuery, Work, memory_estimate};
use crate::rate::{RateLimit, TokenBucket, WaitMillis};
use crate::search::SearchQuery;
use crate::worker::{SubKey, Worker};

const MAX_UNREAD_REPLY_BYTES: usize = 64 * 1024;
const RECEIPT_BYTES_ESTIMATE: usize = 256;
const HELD_EVENT_OVERHEAD_BYTES: usize = 32;
const COUNT_OF_SEARCH: &str = "unsupported: COUNT cannot be combined with `search`";
const TOO_MUCH_WORK: &str = "error: this query needs too much work, please narrow it down";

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
    weight: Weight,
    held_until_eose: Option<Vec<Bytes>>,
    is_superseded: bool,
}

impl Subscription {
    fn load(&self) -> usize {
        match self.held_until_eose {
            _ if self.is_superseded => 0,
            Some(_) => self.weight.while_running(),
            None => self.weight.after_running(),
        }
    }
}

#[derive(Debug)]
struct AdmittedReq {
    id: SubscriptionId,
    filters: Vec<Filter>,
    searches: Vec<Filter>,
    weight: Weight,
    slot: usize,
    superseded_slot: Option<usize>,
}

#[derive(Debug)]
struct Registering {
    req: AdmittedReq,
    _reserved_memory: MemoryShare,
}

#[derive(Debug)]
pub enum Submission {
    Write(LiveEvent),
    Broadcast(LiveEvent),
}

#[derive(Debug)]
pub struct Session {
    client: Client,
    limits: Arc<Limits>,
    query_slice_bytes: usize,
    outbox: Outbox,
    subscriptions: Vec<Option<Subscription>>,
    registering: Option<Registering>,
    next_serial: u64,
    waiting_jobs: VecDeque<QueryJob>,
    slice_in_flight: bool,
    pending_counts: usize,
    load: ConnectionLoad,
    held_bytes: usize,
    receipts_expected: usize,
    received: Received,
    event_rate: TokenBucket,
    req_rate: TokenBucket,
    phase: Phase,
}

impl Session {
    pub fn new(
        client: Client,
        limits: Arc<Limits>,
        query_slice_bytes: usize,
        send_memory: &MemoryTotal,
        source_load: SourceLoad,
    ) -> Self {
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
            client,
            limits,
            query_slice_bytes,
            outbox: Outbox::new(send_memory),
            subscriptions: Vec::new(),
            registering: None,
            next_serial: 0,
            waiting_jobs: VecDeque::new(),
            slice_in_flight: false,
            pending_counts: 0,
            load: ConnectionLoad::new(source_load),
            held_bytes: 0,
            receipts_expected: 0,
            received: Received::default(),
            event_rate: TokenBucket::new(event_rate, now),
            req_rate: TokenBucket::new(req_rate, now),
            phase: Phase::Open,
        }
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn received(&self) -> Received {
        self.received
    }

    pub fn outbox(&self) -> &Outbox {
        &self.outbox
    }

    pub fn outbox_mut(&mut self) -> &mut Outbox {
        &mut self.outbox
    }

    pub fn memory_held_by_slow_reading(&self) -> usize {
        match self.outbox.memory_left_by_last_write() {
            0 => 0,
            left => left + self.held_bytes,
        }
    }

    pub fn is_waiting_for_receipts(&self) -> bool {
        self.receipts_expected > 0
    }

    pub fn accepts_messages(&self) -> bool {
        self.registering.is_none() && self.has_room_for_replies()
    }

    fn has_room_for_replies(&self) -> bool {
        let expected = self
            .receipts_expected
            .saturating_mul(RECEIPT_BYTES_ESTIMATE);
        self.outbox.reply_bytes().saturating_add(expected) < MAX_UNREAD_REPLY_BYTES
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
            Ok(ClientMessage::Event(event)) => return self.on_event(worker, event, text.len()),
            Ok(ClientMessage::Req(request)) => {
                self.note_request(worker, RequestKind::Req, &request);
                self.on_req(worker, request);
            }
            Ok(ClientMessage::Count(request)) => {
                self.note_request(worker, RequestKind::Count, &request);
                self.on_count(worker, request);
            }
            Ok(ClientMessage::Close(id)) => {
                if let Some(log) = worker.access_log() {
                    log.query(self.client, QueryVerb::Close, id.as_str(), None);
                }
                self.end_subscription(worker, id.as_str());
            }
            Ok(ClientMessage::Auth(event)) => {
                if self.passes_request_rate() {
                    self.reply_ok(&event, false, "error: authentication is not supported");
                }
            }
            Err(error) => {
                self.note_malformed(worker, text, &error.reply);
                if self.passes_request_rate() {
                    if let Some(id) = policy::subscription_ended_by(&error) {
                        self.end_subscription(worker, id);
                    }
                    self.outbox.push_text(|out| error.write_reply(out));
                }
            }
        }
        None
    }

    fn note_request(&mut self, worker: &Worker, kind: RequestKind, request: &Request) {
        self.received.queries += 1;
        self.note_query(
            worker,
            kind,
            request.id.as_str(),
            Some(request.filters.len()),
        );
    }

    fn note_query(&self, worker: &Worker, kind: RequestKind, id: &str, filters: Option<usize>) {
        if let Some(log) = worker.access_log() {
            let verb = match kind {
                RequestKind::Req => QueryVerb::Req,
                RequestKind::Count => QueryVerb::Count,
            };
            log.query(self.client, verb, id, filters);
        }
    }

    fn note_malformed(&mut self, worker: &Worker, text: &str, reply: &ErrorReply) {
        let label = ClientMessage::label_of(text);
        match label {
            Some("EVENT") => self.received.events += 1,
            Some("REQ" | "COUNT") => self.received.queries += 1,
            _ => {}
        }
        match reply {
            ErrorReply::Ok(event_id) if label == Some("EVENT") => {
                if let Some(log) = worker.access_log() {
                    log.malformed_event(self.client, event_id);
                }
            }
            ErrorReply::Notice | ErrorReply::Ok(_) => {}
            ErrorReply::Closed {
                request,
                subscription_id,
            } => self.note_query(worker, *request, subscription_id, None),
        }
    }

    fn note_event(&self, worker: &Worker, event: &Event, result: EventResult) {
        if let Some(log) = worker.access_log() {
            log.event(self.client, event, result);
        }
    }

    pub fn on_unsupported_data(&mut self) {
        if self.passes_request_rate() {
            self.reply_notice("invalid: only text messages are supported");
        }
    }

    fn passes_request_rate(&mut self) -> bool {
        let is_within_rate = self.req_rate.take(Instant::now()).is_ok();
        if !is_within_rate {
            self.reply_notice("rate-limited: too many requests");
        }
        is_within_rate
    }

    fn reply_notice(&mut self, message: &str) {
        self.outbox.push_message(RelayMessage::Notice { message });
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

    fn on_event(
        &mut self,
        worker: &Worker,
        event: Event,
        message_len: usize,
    ) -> Option<Submission> {
        self.received.events += 1;
        if let Err(WaitMillis(wait)) = self.event_rate.take(Instant::now()) {
            self.note_event(worker, &event, EventResult::RATE_LIMITED);
            self.outbox.push_message(RelayMessage::Ok {
                event_id: &event.id,
                accepted: false,
                message: "rate-limited: too many events",
                params: Some(&wait.to_string()),
            });
            return None;
        }
        if let Some(refusal) = policy::refuse_event(&self.limits, &event, unix_now()) {
            worker.shared().refused_events.report(&refusal, event.kind);
            self.note_event(worker, &event, EventResult::Refused(refusal.name_in_log()));
            self.reply_ok(&event, false, &refusal.to_string());
            return None;
        }
        let mut json = Vec::with_capacity(message_len);
        if let Err(error) = event.verify_id_and_write_json(&mut json) {
            self.note_event(worker, &event, error.into());
            self.reply_ok(&event, false, &format!("invalid: {error}"));
            return None;
        }
        if let Some(reason) = refuse_too_little_work(self.limits.min_pow_difficulty, &event) {
            self.note_event(worker, &event, EventResult::TOO_LITTLE_WORK);
            self.reply_ok(&event, false, &reason);
            return None;
        }
        match worker.store().contains(&event.id) {
            Ok(false) => {}
            Ok(true) => {
                self.note_event(worker, &event, EventResult::Duplicate);
                self.reply_outcome(&event.id, WriteResult::Decided(WriteOutcome::Duplicate));
                return None;
            }
            Err(error) => {
                tracing::error!(%error, "cannot check whether the event is already stored");
                self.note_event(worker, &event, EventResult::Failed);
                self.reply_outcome(&event.id, WriteResult::Failed);
                return None;
            }
        }
        if let Err(error) = event.verify_signature_of_claimed_id() {
            self.note_event(worker, &event, error.into());
            self.reply_ok(&event, false, &format!("invalid: {error}"));
            return None;
        }

        let body = EventBody::from_json(json, worker.send_memory());
        if classify(event.kind) == KindClass::Ephemeral {
            self.note_event(worker, &event, EventResult::Broadcast);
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
            params: None,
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
                WriteOutcome::Full => (false, "error: the relay is out of storage space"),
            },
            WriteResult::Failed => (false, "error: could not store the event"),
        };
        self.outbox.push_message(RelayMessage::Ok {
            event_id,
            accepted,
            message,
            params: None,
        });
    }

    fn on_req(&mut self, worker: &Worker, request: Request) {
        let Request { id, mut filters } = request;
        let registers_at_once = Worker::registers_at_once(&filters);
        let mut superseded_slot = self.slot_of(id.as_str());
        if let Some(slot) = superseded_slot {
            if registers_at_once || !worker.has_room_for_subscriptions() {
                self.end_slot(worker, slot);
                superseded_slot = None;
            } else {
                self.supersede(slot);
            }
        }
        let weight = Weight::of_req(&filters);
        if !self.admits(worker, &id, weight) {
            if let Some(slot) = superseded_slot {
                self.end_slot(worker, slot);
            }
            return;
        }
        policy::clamp_limits(&self.limits, &mut filters);
        let needed_memory =
            memory_estimate(&filters, weight).saturating_add(estimate_memory(&filters));
        let searches = filters
            .extract_if(.., |filter| filter.search.is_some())
            .collect();
        let req = AdmittedReq {
            id,
            filters,
            searches,
            weight,
            slot: self.free_slot(),
            superseded_slot,
        };
        if registers_at_once {
            if !req.filters.is_empty() {
                worker.subscribe(self.key(req.slot), &req.filters);
            }
            self.open_subscription(worker, req);
        } else {
            self.registering = Some(Registering {
                req,
                _reserved_memory: worker.subscription_memory().share_of(needed_memory),
            });
        }
    }

    pub fn register_some(&mut self, worker: &Worker) -> bool {
        let Some(registering) = self.registering.take() else {
            return false;
        };
        let req = &registering.req;
        if worker.subscribe_some(self.key(req.slot), &req.filters) {
            self.open_subscription(worker, registering.req);
        } else {
            self.registering = Some(registering);
        }
        true
    }

    fn open_subscription(&mut self, worker: &Worker, registered: AdmittedReq) {
        let AdmittedReq {
            id,
            mut filters,
            searches,
            weight,
            slot,
            superseded_slot,
        } = registered;
        if let Some(superseded) = superseded_slot {
            self.end_slot(worker, superseded);
        }
        let mut event_prefix = Vec::new();
        RelayMessage::write_event_prefix(id.as_str(), &mut event_prefix);
        let event_prefix = event_prefix.into_boxed_slice();
        let serial = self.next_serial;
        self.next_serial += 1;
        let now = unix_now();
        let search = (worker.search().filter(|_| !searches.is_empty()))
            .map(|index| SearchQuery::new(index, searches, now, &mut filters));
        let stored = StoredQuery::new(
            serial,
            event_prefix.clone(),
            filters,
            search,
            weight,
            now,
            worker.subscription_memory(),
        );
        let subscription = Subscription {
            id,
            serial,
            event_prefix,
            weight,
            held_until_eose: Some(Vec::new()),
            is_superseded: false,
        };
        if let Some(place) = self.subscriptions.get_mut(slot) {
            *place = Some(subscription);
        }
        if stored.is_done() {
            self.finish_stored_events(slot);
        } else {
            self.waiting_jobs.push_back(QueryJob {
                worker: worker.index(),
                conn: self.client.conn,
                work: Work::Stored(stored),
            });
        }
    }

    fn on_count(&mut self, worker: &Worker, request: Request) {
        if request.filters.iter().any(|filter| filter.search.is_some()) {
            if self.passes_request_rate() {
                self.reply_closed(&request.id, COUNT_OF_SEARCH);
            }
            return;
        }
        let weight = Weight::of_count(&request.filters);
        if !self.admits(worker, &request.id, weight) {
            return;
        }
        let Request { id, filters } = request;
        self.pending_counts += 1;
        self.waiting_jobs.push_back(QueryJob {
            worker: worker.index(),
            conn: self.client.conn,
            work: Work::Count(CountQuery::new(
                id,
                filters,
                weight,
                unix_now(),
                worker.subscription_memory(),
            )),
        });
    }

    fn admits(&mut self, worker: &Worker, id: &SubscriptionId, weight: Weight) -> bool {
        if let Err(WaitMillis(wait)) = self.req_rate.take(Instant::now()) {
            self.outbox.push_message(RelayMessage::Closed {
                subscription_id: id.as_str(),
                message: "rate-limited: too many requests",
                params: Some(&wait.to_string()),
            });
            return false;
        }
        let refusal = policy::refuse_subscription_id(&self.limits, id)
            .or_else(|| policy::refuse_heavy_request(&self.limits, weight))
            .or_else(|| self.refuse_for_open_work(weight))
            .or_else(|| {
                (!worker.has_room_for_subscriptions())
                    .then(|| "error: the relay has too many subscriptions and queries".to_owned())
            })
            .or_else(|| self.count_unless_source_is_over_limit(weight));
        if let Some(reason) = &refusal {
            self.reply_closed(id, reason);
        }
        refusal.is_none()
    }

    fn refuse_for_open_work(&self, weight: Weight) -> Option<String> {
        let max_open = self.limits.max_subscriptions;
        let open = self.subscriptions.iter().flatten();
        let staying = open.filter(|open| !open.is_superseded).count();
        if staying + self.pending_counts >= max_open {
            return Some(format!(
                "error: too many open subscriptions (at most {max_open})"
            ));
        }
        let max_load = self.limits.max_filter_values_per_connection;
        (self.load.used() + weight.while_running() > max_load).then(|| {
            format!(
                "error: open subscriptions have too many filter values or author and kind pairs (at most {max_load})"
            )
        })
    }

    fn count_unless_source_is_over_limit(&mut self, weight: Weight) -> Option<String> {
        let max_load = self.limits.max_filter_values_per_ip;
        (!self.load.try_add(weight.while_running())).then(|| {
            format!(
                "error: open subscriptions from your address have too many filter values or author and kind pairs (at most {max_load})"
            )
        })
    }

    fn reply_closed(&mut self, id: &SubscriptionId, reason: &str) {
        self.outbox.push_message(RelayMessage::Closed {
            subscription_id: id.as_str(),
            message: reason,
            params: None,
        });
    }

    fn key(&self, slot: usize) -> SubKey {
        SubKey {
            conn: self.client.conn,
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

    fn slot_of(&self, id: &str) -> Option<usize> {
        self.subscriptions
            .iter()
            .position(|place| place.as_ref().is_some_and(|open| open.id.as_str() == id))
    }

    fn end_subscription(&mut self, worker: &Worker, id: &str) {
        if let Some(slot) = self.slot_of(id) {
            self.end_slot(worker, slot);
        }
    }

    fn supersede(&mut self, slot: usize) {
        if let Some(Some(open)) = self.subscriptions.get_mut(slot) {
            self.load.give_back(open.load());
            open.is_superseded = true;
        }
    }

    fn end_slot(&mut self, worker: &Worker, slot: usize) -> Option<Subscription> {
        let ended = self.subscriptions.get_mut(slot)?.take()?;
        worker.unsubscribe(self.key(slot));
        self.load.give_back(ended.load());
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
        if let Some(ended) = self.end_slot(worker, slot)
            && !ended.is_superseded
        {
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
            None => self
                .outbox
                .push_shared_text(&subscription.event_prefix, shared),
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
                    SliceEnd::Done => self.finish_stored_events(slot),
                    SliceEnd::TooMuchWork => self.close_slot(worker, slot, TOO_MUCH_WORK),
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
                    SliceEnd::TooMuchWork => self.reply_closed(&count.id, TOO_MUCH_WORK),
                    SliceEnd::Failed => {
                        self.reply_closed(&count.id, "error: could not count the stored events");
                    }
                }
                self.pending_counts -= 1;
                self.load.give_back(count.weight.while_running());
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
        let load_while_running = subscription.load();
        let held_until_eose = subscription.held_until_eose.take();
        self.load
            .give_back(load_while_running.saturating_sub(subscription.load()));
        for held in held_until_eose.into_iter().flatten() {
            self.held_bytes -= held_cost(&held);
            self.outbox
                .push_shared_text(&subscription.event_prefix, &held);
        }
    }

    pub fn abandon(&mut self, worker: &Worker) {
        self.end_everything(worker);
        self.outbox.clear();
        self.phase = Phase::Abandoned;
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
        if let Some(registering) = self.registering.take() {
            worker.unsubscribe(self.key(registering.req.slot));
        }
        for slot in 0..self.subscriptions.len() {
            self.end_slot(worker, slot);
        }
        self.waiting_jobs.clear();
        self.load.give_back_everything();
    }
}

fn held_cost(shared: &Bytes) -> usize {
    shared.len() + HELD_EVENT_OVERHEAD_BYTES
}
