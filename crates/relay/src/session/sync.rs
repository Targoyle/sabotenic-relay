use bytes::Bytes;
use sabotenic_proto::{Filter, SubscriptionId, SyncMessage, SyncRequest};
use sabotenic_store::Query;
use tokio::time::Instant;

use super::{Session, TOO_MANY_REQUESTS};
use crate::access_log::QueryVerb;
use crate::clock::unix_now;
use crate::load::Load;
use crate::metrics::{self, OngoingSync, SyncRefusalReason};
use crate::policy::{self, Weight};
use crate::query::{QueryJob, RequestLoad, SliceEnd, Work, memory_estimate};
use crate::rate::WaitMillis;
use crate::sync::{Refusal, SyncJob};
use crate::worker::Worker;

const SYNC_TURNED_OFF: &str = "unsupported: this relay does not support NEG-OPEN";
const SYNC_OF_SEARCH: &str = "unsupported: NEG-OPEN cannot be combined with `search`";
const NOT_OPEN: &str = "closed: no sync is open with this id";
const OUT_OF_TURN: &str = "invalid: NEG-MSG arrived before the previous message was answered";
const TOO_SLOW: &str = "closed: you took too long to respond!";
const TOO_MUCH_WORK: &str = "blocked: this query needs too much work, please narrow it down";
const STORE_FAILED: &str = "error: could not read the stored events";

#[derive(Debug)]
pub(super) struct OpenSync {
    id: SubscriptionId,
    serial: u64,
    load: Load,
    turn: Turn,
    _counted: OngoingSync,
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
            self.reply_refusal(id.as_str(), &refusal);
        }
    }

    pub(super) fn on_neg_msg(&mut self, worker: &Worker, message: SyncMessage) {
        let SyncMessage { id, message } = message;
        let open = self.syncs.iter_mut().find(|sync| sync.id == id);
        let Some(sync) = open else {
            let (reason, message) = match (self.takes_token(), worker.nips().nip77) {
                (false, _) => (SyncRefusalReason::RateLimited, TOO_MANY_REQUESTS),
                (true, true) => (SyncRefusalReason::NotOpen, NOT_OPEN),
                (true, false) => (SyncRefusalReason::Unsupported, SYNC_TURNED_OFF),
            };
            return self.reply_refusal(id.as_str(), &Refusal::new(reason, message));
        };
        let Turn::Client { mut job, .. } = std::mem::replace(&mut sync.turn, Turn::Relay) else {
            self.end_sync(id.as_str());
            let refusal = Refusal::new(SyncRefusalReason::OutOfTurn, OUT_OF_TURN);
            return self.reply_refusal(id.as_str(), &refusal);
        };
        if let Err(full) = job.receive(message) {
            self.end_sync(id.as_str());
            return self.reply_refusal(id.as_str(), &full.into());
        }
        self.queue_when_rate_allows(worker, job, Instant::now());
    }

    pub(super) fn on_neg_close(&mut self, worker: &Worker, id: &SubscriptionId) {
        self.note_sync(worker, QueryVerb::NegClose, id.as_str(), None);
        if self.end_sync(id.as_str()) {
            metrics::count_finished_sync();
        }
    }

    pub(super) fn on_malformed_sync_message(
        &mut self,
        worker: &Worker,
        label: Option<&str>,
        id: &str,
    ) {
        if label == Some("NEG-OPEN") {
            self.note_sync(worker, QueryVerb::NegOpen, id, None);
        }
        self.end_sync(id);
    }

    pub(super) fn on_sync_slice(&mut self, job: QueryJob, frames: Bytes, end: SliceEnd) {
        let Work::Sync(sync) = &job.work else {
            return;
        };
        let (serial, refused_for) = (sync.serial, sync.refused_for());
        let Some(position) = self.syncs.iter().position(|open| open.serial == serial) else {
            return;
        };
        match end {
            SliceEnd::More => self.waiting_jobs.push_back(job),
            SliceEnd::Done => {
                self.outbox.push_query_frames(frames);
                match refused_for {
                    None => self.wait_for_client(position, job.work),
                    Some(reason) => {
                        metrics::count_refused_sync(reason);
                        self.end_sync_at(position);
                    }
                }
            }
            SliceEnd::TooMuchWork => {
                self.close_sync(position, SyncRefusalReason::TooMuchWork, TOO_MUCH_WORK);
            }
            SliceEnd::Failed => {
                self.close_sync(position, SyncRefusalReason::ReadFailed, STORE_FAILED);
            }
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
                    self.close_sync(position, SyncRefusalReason::TimedOut, TOO_SLOW);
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
            memory_estimate(&filters, weight, &self.viewer),
            Query::for_viewer(filters, unix_now(), self.viewer.clone()),
            rules,
            rules.memory.share_for(self.client.source),
        );
        job.receive(message)?;
        let load = RequestLoad::of_sync(weight);
        if let Some((over, message)) = self.count_unless_source_is_over_limit(load.while_running) {
            return Err(Refusal::new(over.into(), message));
        }
        self.syncs.push(OpenSync {
            id,
            serial,
            load: load.while_running,
            turn: Turn::Relay,
            _counted: OngoingSync::begin(),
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
        let refused = |reason| move |message: String| Refusal::new(reason, message);
        if !self.takes_token() {
            return Some(Refusal::new(
                SyncRefusalReason::RateLimited,
                TOO_MANY_REQUESTS,
            ));
        }
        if !worker.nips().nip77 {
            return Some(Refusal::new(
                SyncRefusalReason::Unsupported,
                SYNC_TURNED_OFF,
            ));
        }
        if let Some(message) = self.refuse_unauthenticated_reading(worker) {
            return Some(Refusal::new(SyncRefusalReason::AuthRequired, message));
        }
        if filters.iter().any(|filter| filter.search.is_some()) {
            return Some(Refusal::new(SyncRefusalReason::Unsupported, SYNC_OF_SEARCH));
        }
        let max_open = worker.shared().syncs.max_per_connection;
        if self.syncs.len() >= max_open {
            let message = format!("error: too many open syncs (at most {max_open})");
            return Some(Refusal::new(SyncRefusalReason::TooManySyncs, message));
        }
        policy::refuse_subscription_id(&self.limits, id)
            .map(refused(SyncRefusalReason::SubscriptionIdTooLong))
            .or_else(|| {
                policy::refuse_heavy_request(&self.limits, weight)
                    .map(refused(SyncRefusalReason::RequestTooHeavy))
            })
            .or_else(|| {
                self.refuse_reading_only_hidden_events(worker, filters)
                    .map(refused(SyncRefusalReason::RestrictedReading))
            })
            .or_else(|| {
                let refusal = self.refuse_for_filter_values(weight);
                refusal
                    .map(|(_, message)| message)
                    .map(refused(SyncRefusalReason::ConnectionTooHeavy))
            })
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
            self.load.give_back(std::mem::take(&mut sync.load));
        }
    }

    fn end_sync(&mut self, id: &str) -> bool {
        let found = self.syncs.iter().position(|sync| sync.id.as_str() == id);
        found.map(|position| self.end_sync_at(position)).is_some()
    }

    fn end_sync_at(&mut self, position: usize) -> SubscriptionId {
        let ended = self.syncs.swap_remove(position);
        self.load.give_back(ended.load);
        self.waiting_jobs
            .retain(|job| !matches!(&job.work, Work::Sync(sync) if sync.serial == ended.serial));
        ended.id
    }

    fn close_sync(&mut self, position: usize, reason: SyncRefusalReason, message: &str) {
        let id = self.end_sync_at(position);
        self.reply_refusal(id.as_str(), &Refusal::new(reason, message));
    }

    fn reply_refusal(&mut self, id: &str, refusal: &Refusal) {
        metrics::count_refused_sync(refusal.reason);
        self.outbox.push_message(refusal.as_reply_to(id));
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
