use bytes::Bytes;
use sabotenic_proto::{
    ClientMessage, ClientMessageError, Filter, RelayMessage, SubscriptionId, SyncMessage,
    SyncRequest,
};
use sabotenic_store::Query;
use tokio::time::Instant;

use super::Session;
use crate::access_log::QueryVerb;
use crate::clock::unix_now;
use crate::policy::{self, Weight};
use crate::query::{QueryJob, SliceEnd, Work, memory_estimate};
use crate::rate::WaitMillis;
use crate::sync::{Refusal, SyncJob};
use crate::worker::Worker;

const SYNC_TURNED_OFF: &str = "unsupported: this relay does not support NEG-OPEN";
const SYNC_OF_SEARCH: &str = "unsupported: NEG-OPEN cannot be combined with `search`";
const TOO_MANY_REQUESTS: &str = "rate-limited: too many requests";
const NOT_OPEN: &str = "closed: no sync is open with this id";
const OUT_OF_TURN: &str = "invalid: NEG-MSG arrived before the previous message was answered";
const TOO_SLOW: &str = "closed: you took too long to respond!";
const TOO_MUCH_WORK: &str = "blocked: this query needs too much work, please narrow it down";
const STORE_FAILED: &str = "error: could not read the stored events";

#[derive(Debug)]
pub(super) struct OpenSync {
    id: SubscriptionId,
    serial: u64,
    filter_values: usize,
    turn: Turn,
}

#[derive(Debug)]
enum Turn {
    Relay,
    RelayOnceRateAllows { at: Instant, job: Box<SyncJob> },
    Client { since: Instant, job: Box<SyncJob> },
}

impl Session {
    pub(super) fn on_neg_open(&mut self, worker: &Worker, request: SyncRequest) {
        self.received.queries += 1;
        self.note_sync(worker, QueryVerb::NegOpen, request.id.as_str(), Some(1));
        self.end_sync(request.id.as_str());
        let id = request.id.clone();
        if let Err(refusal) = self.open_sync(worker, request) {
            self.outbox.push_message(refusal.as_reply_to(id.as_str()));
        }
    }

    pub(super) fn on_neg_msg(&mut self, worker: &Worker, message: SyncMessage) {
        let SyncMessage { id, message } = message;
        let open = self.syncs.iter_mut().find(|sync| sync.id == id);
        let Some(sync) = open else {
            let reason = match (self.takes_token(), worker.nips().nip77) {
                (false, _) => TOO_MANY_REQUESTS,
                (true, true) => NOT_OPEN,
                (true, false) => SYNC_TURNED_OFF,
            };
            return self.reply_neg_err(id.as_str(), reason);
        };
        let Turn::Client { mut job, .. } = std::mem::replace(&mut sync.turn, Turn::Relay) else {
            self.end_sync(id.as_str());
            return self.reply_neg_err(id.as_str(), OUT_OF_TURN);
        };
        if let Err(full) = job.receive(message) {
            self.end_sync(id.as_str());
            let refusal = Refusal::from(full);
            return self.outbox.push_message(refusal.as_reply_to(id.as_str()));
        }
        self.queue_when_rate_allows(worker, job, Instant::now());
    }

    pub(super) fn on_neg_close(&mut self, worker: &Worker, id: &SubscriptionId) {
        self.note_sync(worker, QueryVerb::NegClose, id.as_str(), None);
        self.end_sync(id.as_str());
    }

    pub(super) fn on_unreadable_sync_message(
        &mut self,
        worker: &Worker,
        text: &str,
        error: &ClientMessageError,
        id: &str,
    ) {
        if ClientMessage::label_of(text) == Some("NEG-OPEN") {
            self.received.queries += 1;
            self.note_sync(worker, QueryVerb::NegOpen, id, None);
        }
        self.end_sync(id);
        if self.takes_token() {
            self.outbox.push_text(|out| error.write_reply(out));
        } else if SubscriptionId::new(id).is_ok() {
            self.reply_neg_err(id, TOO_MANY_REQUESTS);
        } else {
            self.reply_notice(TOO_MANY_REQUESTS);
        }
    }

    pub(super) fn on_sync_slice(&mut self, job: QueryJob, frames: Bytes, end: SliceEnd) {
        let Work::Sync(sync) = &job.work else {
            return;
        };
        let (serial, is_open) = (sync.serial, sync.is_open());
        let Some(position) = self.syncs.iter().position(|open| open.serial == serial) else {
            return;
        };
        match end {
            SliceEnd::More => self.waiting_jobs.push_back(job),
            SliceEnd::Done => {
                self.outbox.push_query_frames(frames);
                if is_open {
                    self.wait_for_client(position, job.work);
                } else {
                    self.end_sync_at(position);
                }
            }
            SliceEnd::TooMuchWork => self.close_sync(position, TOO_MUCH_WORK),
            SliceEnd::Failed => self.close_sync(position, STORE_FAILED),
        }
    }

    pub fn next_sync_deadline(&self, worker: &Worker) -> Option<Instant> {
        let idle_timeout = worker.shared().syncs.idle_timeout;
        let deadlines = self.syncs.iter().filter_map(|sync| match &sync.turn {
            Turn::Relay => None,
            Turn::RelayOnceRateAllows { at, .. } => Some(*at),
            Turn::Client { since, .. } => Some(*since + idle_timeout),
        });
        deadlines.min()
    }

    pub fn on_sync_timer(&mut self, worker: &Worker, now: Instant) {
        let idle_timeout = worker.shared().syncs.idle_timeout;
        for position in (0..self.syncs.len()).rev() {
            let Some(sync) = self.syncs.get_mut(position) else {
                continue;
            };
            match std::mem::replace(&mut sync.turn, Turn::Relay) {
                Turn::Client { since, .. } if now >= since + idle_timeout => {
                    self.close_sync(position, TOO_SLOW);
                }
                Turn::RelayOnceRateAllows { at, job } if now >= at => {
                    self.queue_when_rate_allows(worker, job, now);
                }
                unchanged => sync.turn = unchanged,
            }
        }
    }

    fn open_sync(&mut self, worker: &Worker, request: SyncRequest) -> Result<(), Refusal> {
        let SyncRequest {
            id,
            filter,
            message,
        } = request;
        let filters = vec![filter];
        let weight = Weight::of_req(&filters);
        if let Some(refusal) = self.refuse_sync(worker, &id, &filters, weight) {
            return Err(refusal);
        }
        let rules = &worker.shared().syncs;
        let serial = self.next_serial;
        self.next_serial += 1;
        let mut job = SyncJob::new(
            serial,
            id.clone(),
            memory_estimate(&filters, weight),
            Query::new(filters, unix_now()),
            rules,
            rules.memory.share_for(self.client.source),
        );
        job.receive(message)?;
        if let Some(reason) = self.count_unless_source_is_over_limit(weight) {
            return Err(reason.into());
        }
        self.syncs.push(OpenSync {
            id,
            serial,
            filter_values: weight.while_running(),
            turn: Turn::Relay,
        });
        self.queue_sync(worker, Box::new(job));
        Ok(())
    }

    fn refuse_sync(
        &mut self,
        worker: &Worker,
        id: &SubscriptionId,
        filters: &[Filter],
        weight: Weight,
    ) -> Option<Refusal> {
        if !self.takes_token() {
            return Some(TOO_MANY_REQUESTS.into());
        }
        if !worker.nips().nip77 {
            return Some(SYNC_TURNED_OFF.into());
        }
        if filters.iter().any(|filter| filter.search.is_some()) {
            return Some(SYNC_OF_SEARCH.into());
        }
        let max_open = worker.shared().syncs.max_per_connection;
        if self.syncs.len() >= max_open {
            return Some(format!("error: too many open syncs (at most {max_open})").into());
        }
        policy::refuse_subscription_id(&self.limits, id)
            .or_else(|| policy::refuse_heavy_request(&self.limits, weight))
            .or_else(|| self.refuse_for_filter_values(weight))
            .map(Refusal::from)
    }

    fn queue_when_rate_allows(&mut self, worker: &Worker, job: Box<SyncJob>, now: Instant) {
        let Err(WaitMillis(wait)) = self.req_rate.take(now) else {
            return self.queue_sync(worker, job);
        };
        let open = self.syncs.iter_mut().find(|sync| sync.serial == job.serial);
        if let Some(sync) = open {
            let at = now + std::time::Duration::from_millis(wait);
            sync.turn = Turn::RelayOnceRateAllows { at, job };
        }
    }

    fn queue_sync(&mut self, worker: &Worker, job: Box<SyncJob>) {
        self.waiting_jobs.push_back(QueryJob {
            worker: worker.index(),
            conn: self.client.conn,
            work: Work::Sync(job),
        });
    }

    fn wait_for_client(&mut self, position: usize, work: Work) {
        if let Some(sync) = self.syncs.get_mut(position)
            && let Work::Sync(job) = work
        {
            let since = Instant::now();
            sync.turn = Turn::Client { since, job };
            let filter_values = std::mem::take(&mut sync.filter_values);
            self.load.give_back(filter_values);
        }
    }

    fn end_sync(&mut self, id: &str) {
        let found = self.syncs.iter().position(|sync| sync.id.as_str() == id);
        if let Some(position) = found {
            self.end_sync_at(position);
        }
    }

    fn end_sync_at(&mut self, position: usize) -> SubscriptionId {
        let ended = self.syncs.swap_remove(position);
        self.load.give_back(ended.filter_values);
        self.waiting_jobs
            .retain(|job| !matches!(&job.work, Work::Sync(sync) if sync.serial == ended.serial));
        ended.id
    }

    fn close_sync(&mut self, position: usize, reason: &str) {
        let id = self.end_sync_at(position);
        self.reply_neg_err(id.as_str(), reason);
    }

    fn reply_neg_err(&mut self, id: &str, reason: &str) {
        self.outbox.push_message(RelayMessage::NegErr {
            subscription_id: id,
            message: reason,
            max_records: None,
        });
    }

    fn takes_token(&mut self) -> bool {
        self.req_rate.take(Instant::now()).is_ok()
    }

    fn note_sync(&self, worker: &Worker, verb: QueryVerb, id: &str, filters: Option<usize>) {
        if let Some(log) = worker.access_log() {
            log.query(self.client, verb, id, filters);
        }
    }
}
