mod auth;
mod event;
mod membership;
mod query;
mod sync;

use std::collections::VecDeque;
use std::sync::Arc;

use sabotenic_proto::{
    ClientMessage, ClientMessageError, ErrorReply, Event, RelayMessage, SubscriptionId,
};
use sabotenic_store::Viewer;
use sabotenic_ws::{CloseCode, encode_close, encode_ping, encode_pong};
use tokio::time::Instant;

use self::auth::Authentication;
pub use self::auth::Denial;
use self::query::{Registering, Subscription};
use self::sync::OpenSync;
use crate::access_log::Received;
use crate::config::Limits;
use crate::flow::{Client, LiveEvent};
use crate::load::{ConnectionLoad, SourceLoad};
use crate::memory::MemoryTotal;
use crate::metrics::{self, AwaitedReceipts, ClosedReason, OverRate};
use crate::outbox::Outbox;
use crate::policy;
use crate::query::QueryJob;
use crate::quota::{Quota, StorageCharge};
use crate::rate::{ClientRate, RateLimit, WaitMillis};
use crate::worker::Worker;

const MAX_UNREAD_REPLY_BYTES: usize = 64 * 1024;
const RECEIPT_BYTES_ESTIMATE: usize = 256;
const TOO_MANY_REQUESTS: &str = "rate-limited: too many requests";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Open,
    Closing,
    Abandoned,
}

#[derive(Debug)]
pub enum Submission {
    Write(LiveEvent, StorageCharge),
    Vanish(LiveEvent, StorageCharge),
    Broadcast(LiveEvent),
    Membership(LiveEvent, StorageCharge),
}

impl Submission {
    pub fn live_event(&self) -> &LiveEvent {
        match self {
            Self::Write(live, _)
            | Self::Vanish(live, _)
            | Self::Membership(live, _)
            | Self::Broadcast(live) => live,
        }
    }
}

#[derive(Debug)]
pub struct Session {
    client: Client,
    limits: Arc<Limits>,
    query_slice_bytes: usize,
    outbox: Outbox,
    subscriptions: Vec<Option<Subscription>>,
    registering: Option<Registering>,
    syncs: Vec<OpenSync>,
    next_serial: u64,
    waiting_jobs: VecDeque<QueryJob>,
    slice_in_flight: bool,
    pending_counts: usize,
    load: ConnectionLoad,
    held_bytes: usize,
    receipts_expected: usize,
    awaited_receipts: AwaitedReceipts,
    received: Received,
    authentication: Authentication,
    viewer: Viewer,
    event_rate: ClientRate,
    req_rate: ClientRate,
    quota: Quota,
    phase: Phase,
}

impl Session {
    pub fn new(
        client: Client,
        limits: Arc<Limits>,
        query_slice_bytes: usize,
        send_memory: &MemoryTotal,
        source_load: SourceLoad,
        quota: Quota,
        viewer: Viewer,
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
            syncs: Vec::new(),
            next_serial: 0,
            waiting_jobs: VecDeque::new(),
            slice_in_flight: false,
            pending_counts: 0,
            load: ConnectionLoad::new(source_load),
            held_bytes: 0,
            receipts_expected: 0,
            awaited_receipts: AwaitedReceipts::default(),
            received: Received::default(),
            authentication: Authentication::default(),
            viewer,
            event_rate: ClientRate::of_events(event_rate, quota.clone(), now),
            req_rate: ClientRate::of_requests(req_rate, quota.clone(), now),
            quota,
            phase: Phase::Open,
        }
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn received(&self) -> Received {
        self.received
    }

    pub fn quota(&self) -> &Quota {
        &self.quota
    }

    pub fn viewer(&self) -> &Viewer {
        &self.viewer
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
        let message = ClientMessage::parse_str(text, worker.message_limits());
        metrics::count_message(&message);
        match message {
            Ok(ClientMessage::Event(event)) => return self.on_event(worker, event, text.len()),
            Ok(ClientMessage::Req(request)) => self.on_req(worker, request),
            Ok(ClientMessage::Count(request)) => self.on_count(worker, request),
            Ok(ClientMessage::Close(id)) => self.on_close(worker, &id),
            Ok(ClientMessage::Auth(event)) => self.on_auth(worker, &event),
            Ok(ClientMessage::NegOpen(request)) => self.on_neg_open(worker, request),
            Ok(ClientMessage::NegMsg(message)) => self.on_neg_msg(worker, message),
            Ok(ClientMessage::NegClose(id)) => self.on_neg_close(worker, &id),
            Err(error) => self.on_unreadable(worker, text, &error),
        }
        None
    }

    fn on_unreadable(&mut self, worker: &Worker, text: &str, error: &ClientMessageError) {
        self.note_malformed(worker, text, &error.reply);
        let (reply, reason, params) = match self.req_rate.take(Instant::now()) {
            Ok(()) => (&error.reply, error.reason(), None),
            Err(WaitMillis(wait)) => (
                policy::reply_over_rate(&error.reply),
                TOO_MANY_REQUESTS.to_owned(),
                Some(wait.to_string()),
            ),
        };
        let refused_for = match params {
            Some(_) => Err(OverRate),
            None => Ok(error.kind),
        };
        metrics::count_unreadable_message(text, reply, refused_for);
        if let Some(id) = policy::subscription_ended_by(reply) {
            self.end_subscription(worker, id);
        }
        self.outbox
            .push_text(|out| reply.write_to(&reason, params.as_deref(), out));
    }

    fn note_malformed(&mut self, worker: &Worker, text: &str, reply: &ErrorReply) {
        let label = ClientMessage::label_of(text);
        match label {
            Some("EVENT") => self.received.events += 1,
            Some("REQ" | "COUNT" | "NEG-OPEN") => self.received.queries += 1,
            Some("AUTH") => self.note_malformed_auth(worker),
            _ => {}
        }
        match reply {
            ErrorReply::Ok(event_id) if label == Some("EVENT") => {
                if let Some(log) = worker.access_log() {
                    log.malformed_event(self.client, event_id);
                }
            }
            ErrorReply::Notice | ErrorReply::Ok(_) => {}
            ErrorReply::NegErr { subscription_id } => {
                self.on_malformed_sync_message(worker, label, subscription_id);
            }
            ErrorReply::Closed {
                request,
                subscription_id,
            } => self.note_query(worker, *request, subscription_id, None),
        }
    }

    pub fn on_unsupported_data(&mut self) {
        metrics::count_binary_message();
        if self.passes_request_rate() {
            self.reply_notice("invalid: only text messages are supported");
        }
    }

    fn passes_request_rate(&mut self) -> bool {
        let is_within_rate = self.req_rate.take(Instant::now()).is_ok();
        if !is_within_rate {
            self.reply_notice(TOO_MANY_REQUESTS);
        }
        is_within_rate
    }

    fn reply_notice(&mut self, message: &str) {
        self.outbox.push_message(RelayMessage::Notice { message });
    }

    fn reply_ok(&mut self, event: &Event, accepted: bool, message: &str) {
        self.outbox.push_message(RelayMessage::Ok {
            event_id: &event.id,
            accepted,
            message,
            params: None,
        });
    }

    fn reply_closed(&mut self, id: &SubscriptionId, reason: ClosedReason, message: &str) {
        metrics::count_closed_request(reason);
        self.outbox.push_message(RelayMessage::Closed {
            subscription_id: id.as_str(),
            message,
            params: None,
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
        self.cancel_registering(worker);
        for slot in 0..self.subscriptions.len() {
            self.end_slot(worker, slot);
        }
        self.syncs.clear();
        self.waiting_jobs.clear();
        self.load.give_back_everything();
    }
}
