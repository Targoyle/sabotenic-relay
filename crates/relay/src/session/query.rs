use std::sync::Arc;

use bytes::Bytes;
use sabotenic_proto::{Filter, RelayMessage, Request, RequestKind, SubscriptionId};
use sabotenic_store::Completeness;
use tokio::time::Instant;

use super::{Phase, Session, TOO_MANY_REQUESTS};
use crate::access_log::QueryVerb;
use crate::clock::unix_now;
use crate::flow::EventBody;
use crate::load::{Load, OverLimit};
use crate::memory::MemoryShare;
use crate::metrics::{self, ClosedReason, OngoingRegistration};
use crate::policy::{self, Weight};
use crate::query::{
    CountQuery, QueryJob, Reading, RequestLoad, Slice, SliceEnd, StoredQuery, Work, eose_hints,
};
use crate::rate::WaitMillis;
use crate::search::SearchQuery;
use crate::worker::{SubKey, Worker};

const HELD_EVENT_OVERHEAD_BYTES: usize = 32;
const COUNT_TURNED_OFF: &str = "unsupported: this relay does not support COUNT";
const COUNT_OF_SEARCH: &str = "unsupported: COUNT cannot be combined with `search`";
const ONLY_FOR_INVOLVED: &str =
    "events of the requested kinds are only served to their authors or recipients";
const ONLY_FOR_INVOLVED_OR_MEMBERS: &str = "the requested events are only served to their authors or recipients, or to the members of the group";
const SEARCH_FOR_NEW_EVENTS: &str =
    "unsupported: `search` returns stored events only, so it cannot be combined with `limit` 0";
const TOO_MUCH_WORK: &str = "error: this query needs too much work, please narrow it down";

#[derive(Debug)]
pub(super) struct Subscription {
    id: SubscriptionId,
    serial: u64,
    event_prefix: Box<[u8]>,
    load: RequestLoad,
    received_at: Instant,
    held_until_eose: Option<Vec<Bytes>>,
    is_superseded: bool,
}

impl Subscription {
    fn load(&self) -> Load {
        match self.held_until_eose {
            _ if self.is_superseded => Load::default(),
            Some(_) => self.load.while_running,
            None => self.load.after_running,
        }
    }
}

#[derive(Debug)]
struct AdmittedReq {
    id: SubscriptionId,
    filters: Vec<Filter>,
    searches: Vec<Filter>,
    weight: Weight,
    load: RequestLoad,
    received_at: Instant,
    slot: usize,
    superseded_slot: Option<usize>,
}

#[derive(Debug)]
pub(super) struct Registering {
    req: AdmittedReq,
    _reserved_memory: MemoryShare,
    _counted: OngoingRegistration,
}

impl Session {
    pub(super) fn on_req(&mut self, worker: &Worker, request: Request) {
        let received_at = Instant::now();
        self.note_request(worker, RequestKind::Req, &request);
        let Request { id, mut filters } = request;
        if !self.is_within_rate_or_closed(&id) {
            return self.end_subscription(worker, id.as_str());
        }
        policy::clamp_limits(&self.limits, &mut filters);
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
        let index = worker.search().map(Arc::as_ref);
        let load = RequestLoad::of_req(&filters, weight, &self.viewer, index);
        let is_admitted = if filters.iter().any(policy::searches_only_new_events) {
            self.reply_closed(&id, ClosedReason::Unsupported, SEARCH_FOR_NEW_EVENTS);
            false
        } else {
            self.admits(worker, &id, &filters, weight, load)
        };
        if !is_admitted {
            if let Some(slot) = superseded_slot {
                self.end_slot(worker, slot);
            }
            return;
        }
        worker.note_wanted_profiles(&filters);
        let searches = filters
            .extract_if(.., |filter| filter.search.is_some())
            .collect();
        let req = AdmittedReq {
            id,
            filters,
            searches,
            weight,
            load,
            received_at,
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
                _reserved_memory: worker
                    .subscription_memory()
                    .share_of(load.while_running.bytes),
                _counted: OngoingRegistration::begin(),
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

    pub(super) fn cancel_registering(&mut self, worker: &Worker) {
        if let Some(registering) = self.registering.take() {
            worker.unsubscribe(self.key(registering.req.slot));
        }
    }

    fn open_subscription(&mut self, worker: &Worker, registered: AdmittedReq) {
        let AdmittedReq {
            id,
            mut filters,
            searches,
            weight,
            load,
            received_at,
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
            .map(|index| SearchQuery::new(index, searches, self.viewer.clone(), now, &mut filters));
        let reading = Reading {
            viewer: self.viewer.clone(),
            filters,
            weight,
            now,
        };
        let stored = StoredQuery::new(
            serial,
            event_prefix.clone(),
            reading,
            search,
            worker.subscription_memory(),
        )
        .sending_hints(worker.nips().nip67);
        let subscription = Subscription {
            id,
            serial,
            event_prefix,
            load,
            received_at,
            held_until_eose: Some(Vec::new()),
            is_superseded: false,
        };
        if let Some(place) = self.subscriptions.get_mut(slot) {
            *place = Some(subscription);
            metrics::count_opened_subscription();
        }
        if stored.is_done() {
            let completeness = stored.completeness(worker.store());
            self.finish_stored_events(worker, slot, &stored, completeness);
        } else {
            self.waiting_jobs.push_back(QueryJob {
                worker: worker.index(),
                conn: self.client.conn,
                work: Work::Stored(stored),
            });
        }
    }

    pub(super) fn on_count(&mut self, worker: &Worker, request: Request) {
        self.note_request(worker, RequestKind::Count, &request);
        if !self.is_within_rate_or_closed(&request.id) {
            return;
        }
        let has_search = request.filters.iter().any(|filter| filter.search.is_some());
        let unsupported = match worker.nips().nip45 {
            false => Some(COUNT_TURNED_OFF),
            true => has_search.then_some(COUNT_OF_SEARCH),
        };
        if let Some(reason) = unsupported {
            return self.reply_closed(&request.id, ClosedReason::Unsupported, reason);
        }
        let weight = Weight::of_count(&request.filters);
        let load = RequestLoad::of_count(&request.filters, weight, &self.viewer);
        if !self.admits(worker, &request.id, &request.filters, weight, load) {
            return;
        }
        let Request { id, filters } = request;
        let reading = Reading {
            viewer: self.viewer.clone(),
            filters,
            weight,
            now: unix_now(),
        };
        let count = CountQuery::new(id, reading, worker.subscription_memory());
        self.pending_counts += 1;
        self.waiting_jobs.push_back(QueryJob {
            worker: worker.index(),
            conn: self.client.conn,
            work: Work::Count(count),
        });
    }

    pub(super) fn on_close(&mut self, worker: &Worker, id: &SubscriptionId) {
        if let Some(log) = worker.access_log() {
            log.query(self.client, QueryVerb::Close, id.as_str(), None);
        }
        self.end_subscription(worker, id.as_str());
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

    pub(super) fn note_query(
        &self,
        worker: &Worker,
        kind: RequestKind,
        id: &str,
        filters: Option<usize>,
    ) {
        if let Some(log) = worker.access_log() {
            let verb = match kind {
                RequestKind::Req => QueryVerb::Req,
                RequestKind::Count => QueryVerb::Count,
            };
            log.query(self.client, verb, id, filters);
        }
    }

    fn is_within_rate_or_closed(&mut self, id: &SubscriptionId) -> bool {
        let Err(WaitMillis(wait)) = self.req_rate.take(Instant::now()) else {
            return true;
        };
        metrics::count_closed_request(ClosedReason::RateLimited);
        self.outbox.push_message(RelayMessage::Closed {
            subscription_id: id.as_str(),
            message: TOO_MANY_REQUESTS,
            params: Some(&wait.to_string()),
        });
        false
    }

    fn admits(
        &mut self,
        worker: &Worker,
        id: &SubscriptionId,
        filters: &[Filter],
        weight: Weight,
        load: RequestLoad,
    ) -> bool {
        let refusal = self
            .refuse_unauthenticated_reading(worker)
            .map(|message| (ClosedReason::AuthRequired, message))
            .or_else(|| {
                policy::refuse_subscription_id(&self.limits, id)
                    .map(|message| (ClosedReason::SubscriptionIdTooLong, message))
            })
            .or_else(|| {
                policy::refuse_heavy_request(&self.limits, weight)
                    .map(|message| (ClosedReason::RequestTooHeavy, message))
            })
            .or_else(|| {
                self.refuse_reading_only_hidden_events(worker, filters)
                    .map(|message| (ClosedReason::RestrictedReading, message))
            })
            .or_else(|| self.refuse_for_open_work(weight))
            .or_else(|| {
                (!worker.has_room_for_subscriptions()).then(|| {
                    let message = "error: the relay has too many subscriptions and queries";
                    (ClosedReason::SubscriptionMemoryFull, message.to_owned())
                })
            })
            .or_else(|| {
                self.count_unless_source_is_over_limit(load.while_running)
                    .map(|(over, message)| (over.into(), message))
            });
        if let Some((reason, message)) = &refusal {
            self.reply_closed(id, *reason, message);
        }
        refusal.is_none()
    }

    pub(super) fn refuse_reading_only_hidden_events(
        &mut self,
        worker: &Worker,
        filters: &[Filter],
    ) -> Option<String> {
        let reason = match worker.groups() {
            Some(_) => ONLY_FOR_INVOLVED_OR_MEMBERS,
            None => ONLY_FOR_INVOLVED,
        };
        policy::asks_only_for_hidden_events(&self.viewer, filters)
            .then(|| self.deny(worker, reason))
    }

    fn refuse_for_open_work(&self, weight: Weight) -> Option<(ClosedReason, String)> {
        let max_open = self.limits.max_subscriptions;
        let open = self.subscriptions.iter().flatten();
        let staying = open.filter(|open| !open.is_superseded).count();
        if staying + self.pending_counts >= max_open {
            return Some((
                ClosedReason::TooManySubscriptions,
                format!("error: too many open subscriptions (at most {max_open})"),
            ));
        }
        self.refuse_for_filter_values(weight)
    }

    pub(super) fn refuse_for_filter_values(
        &self,
        weight: Weight,
    ) -> Option<(ClosedReason, String)> {
        let max_load = self.limits.max_filter_values_per_connection;
        (self.load.used().values + weight.while_running() > max_load).then(|| {
            let message = format!(
                "error: open subscriptions have too many filter values or author and kind pairs (at most {max_load})"
            );
            (ClosedReason::ConnectionTooHeavy, message)
        })
    }

    pub(super) fn count_unless_source_is_over_limit(
        &mut self,
        load: Load,
    ) -> Option<(OverLimit, String)> {
        let over = self.load.try_add(load).err()?;
        let max = self.limits.max_load_per_source();
        let message = match over {
            OverLimit::Values => format!(
                "error: open subscriptions from your address have too many filter values or author and kind pairs (at most {})",
                max.values
            ),
            OverLimit::Bytes => format!(
                "error: open subscriptions and queries from your address need too much memory (at most {} bytes)",
                max.bytes
            ),
            OverLimit::BytesOfNetwork => format!(
                "error: open subscriptions and queries from your IPv6 /48 network need too much memory (at most {} bytes)",
                self.limits.max_load_per_network().bytes
            ),
        };
        Some((over, message))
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

    pub(super) fn end_subscription(&mut self, worker: &Worker, id: &str) {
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

    pub(super) fn end_slot(&mut self, worker: &Worker, slot: usize) -> Option<Subscription> {
        let ended = self.subscriptions.get_mut(slot)?.take()?;
        metrics::count_ended_subscription();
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

    fn close_slot(&mut self, worker: &Worker, slot: usize, reason: ClosedReason, message: &str) {
        if let Some(ended) = self.end_slot(worker, slot)
            && !ended.is_superseded
        {
            self.reply_closed(&ended.id, reason, message);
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
                        ClosedReason::TooManyHeldEvents,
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
        let Slice {
            job,
            frames,
            end,
            completeness,
        } = slice;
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
                        self.finish_stored_events(worker, slot, stored, completeness);
                    }
                    SliceEnd::TooMuchWork => {
                        self.close_slot(worker, slot, ClosedReason::TooMuchWork, TOO_MUCH_WORK);
                    }
                    SliceEnd::Failed => {
                        let message = "error: could not read the stored events";
                        self.close_slot(worker, slot, ClosedReason::ReadFailed, message);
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
                        hll: count.hll(),
                    }),
                    SliceEnd::TooMuchWork => {
                        self.reply_closed(&count.id, ClosedReason::TooMuchWork, TOO_MUCH_WORK);
                    }
                    SliceEnd::Failed => {
                        let message = "error: could not count the stored events";
                        self.reply_closed(&count.id, ClosedReason::ReadFailed, message);
                    }
                }
                self.pending_counts -= 1;
                self.load.give_back(count.load.while_running);
            }
            Work::Sync(_) => self.on_sync_slice(job, frames, end),
        }
    }

    fn finish_stored_events(
        &mut self,
        worker: &Worker,
        slot: usize,
        stored: &StoredQuery,
        completeness: Completeness,
    ) {
        let suggests_auth = stored.suggests_authentication() && self.has_sent_challenge(worker);
        let Some(Some(subscription)) = self.subscriptions.get_mut(slot) else {
            return;
        };
        self.outbox.push_message(RelayMessage::Eose {
            subscription_id: subscription.id.as_str(),
            hints: eose_hints(completeness, suggests_auth),
        });
        metrics::observe_stored_events_sent(subscription.received_at.elapsed());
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
}

fn held_cost(shared: &Bytes) -> usize {
    shared.len() + HELD_EVENT_OVERHEAD_BYTES
}
