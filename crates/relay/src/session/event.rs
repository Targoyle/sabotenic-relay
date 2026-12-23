use sabotenic_proto::{Event, Id, KindClass, RelayMessage, classify};
use sabotenic_store::WriteOutcome;
use tokio::time::Instant;

use super::{Denial, Phase, Session, Submission};
use crate::access_log::EventResult;
use crate::clock::unix_now;
use crate::flow::{EventBody, LiveEvent, Receipt, WriteResult};
use crate::groups::{
    self, Circumstances, GroupRefusal, KIND_CREATE_GROUP, KIND_JOIN_REQUEST, Seen,
};
use crate::membership::MembershipRequest;
use crate::metrics;
use crate::policy;
use crate::proof_of_work::refuse_too_little_work;
use crate::quota::{StorageCharge, StorageCost};
use crate::rate::WaitMillis;
use crate::refused_events::EventRefusal;
use crate::vanish_request::{asks_to_vanish, refuse_vanish_request};
use crate::worker::Worker;

impl Session {
    pub(super) fn on_event(
        &mut self,
        worker: &Worker,
        event: Event,
        message_len: usize,
    ) -> Option<Submission> {
        self.received.events += 1;
        let received_at = Instant::now();
        if let Err(WaitMillis(wait)) = self.event_rate.take(received_at) {
            self.note_event(worker, &event, EventResult::RATE_LIMITED);
            self.outbox.push_message(RelayMessage::Ok {
                event_id: &event.id,
                accepted: false,
                message: "rate-limited: too many events",
                params: Some(&wait.to_string()),
            });
            return None;
        }
        if worker.nips().nip43
            && let Some(request) = MembershipRequest::of(&event)
        {
            return self.on_membership_request(worker, event, message_len, request, received_at);
        }
        let is_vanish_request = asks_to_vanish(&worker.shared().config, &event);
        let refusal = match is_vanish_request {
            true => self.refuse_vanish_request(worker, &event),
            false => self.refuse_event(worker, &event),
        };
        if let Some(refusal) = refusal {
            if refusal.asks_for_authentication() {
                self.challenge_if_unsent(worker);
            }
            worker.shared().refused_events.report(&refusal, event.kind);
            self.note_event(worker, &event, EventResult::Refused((&refusal).into()));
            self.reply_ok(&event, false, &refusal.to_string());
            return None;
        }
        let mut json = Vec::with_capacity(message_len);
        if let Err(error) = event.verify_id_and_write_json(&mut json) {
            self.note_event(worker, &event, error.into());
            self.reply_ok(&event, false, &format!("invalid: {error}"));
            return None;
        }
        if !is_vanish_request && self.refuse_little_work(worker, &event) {
            return None;
        }
        let is_readable = self.viewer.can_read(&event);
        if !is_readable && self.refuse_wrong_signature(worker, &event) {
            return None;
        }
        if !is_vanish_request && self.refuse_stored(worker, &event) {
            return None;
        }
        if self.refuse_author_as_the_relay(worker, &event) {
            return None;
        }
        if is_readable && self.refuse_wrong_signature(worker, &event) {
            return None;
        }

        let body = EventBody::from_json(json, worker.send_memory());
        if classify(event.kind) == KindClass::Ephemeral {
            if let Some(refusal) = refuse_broadcast_in_group(worker, &event) {
                worker.shared().refused_events.report(&refusal, event.kind);
                self.note_event(worker, &event, EventResult::Refused((&refusal).into()));
                self.reply_ok(&event, false, &refusal.to_string());
                return None;
            }
            self.note_event(worker, &event, EventResult::Broadcast);
            self.reply_outcome(&event.id, WriteResult::Decided(WriteOutcome::Ephemeral));
            return Some(Submission::Broadcast(LiveEvent { event, body }));
        }
        let cost = match is_vanish_request {
            true => StorageCost::of_vanish_request(&event, body.json()),
            false => StorageCost::of(&event, body.json()),
        };
        let cost = match worker.groups() {
            Some(groups) if is_vanish_request => {
                cost.with(groups.settled().cost_added_by_vanishing(&event))
            }
            Some(groups) => cost.with(groups.settled().cost_added_by(&event)),
            None => cost,
        };
        let charge = self.charge_for_storing(worker, &event, cost)?;
        self.receipts_expected += 1;
        self.awaited_receipts.expect(received_at);
        let live = LiveEvent { event, body };
        Some(match is_vanish_request {
            true => Submission::Vanish(live, charge),
            false => Submission::Write(live, charge),
        })
    }

    fn refuse_little_work(&mut self, worker: &Worker, event: &Event) -> bool {
        let Some(reason) = refuse_too_little_work(self.limits.min_pow_difficulty, event) else {
            return false;
        };
        self.note_event(worker, event, EventResult::TOO_LITTLE_WORK);
        self.reply_ok(event, false, &reason);
        true
    }

    fn refuse_stored(&mut self, worker: &Worker, event: &Event) -> bool {
        let result = match worker.store().contains(&event.id) {
            Ok(false) => return false,
            Ok(true) => WriteResult::Decided(WriteOutcome::Duplicate),
            Err(error) => {
                tracing::error!(%error, "cannot check whether the event is already stored");
                WriteResult::Failed
            }
        };
        self.note_event(worker, event, result.into());
        self.reply_outcome(&event.id, result);
        true
    }

    fn refuse_author_as_the_relay(&mut self, worker: &Worker, event: &Event) -> bool {
        if worker.moderation().relay() != Some(event.pubkey) {
            return false;
        }
        let refusal = EventRefusal::AuthorIsTheRelay;
        worker.shared().refused_events.report(&refusal, event.kind);
        self.note_event(worker, event, EventResult::Refused((&refusal).into()));
        self.reply_ok(event, false, &refusal.to_string());
        true
    }

    fn refuse_wrong_signature(&mut self, worker: &Worker, event: &Event) -> bool {
        let Err(error) = event.verify_signature_of_claimed_id() else {
            return false;
        };
        self.note_event(worker, event, error.into());
        self.reply_ok(event, false, &format!("invalid: {error}"));
        true
    }

    pub(super) fn charge_for_storing(
        &mut self,
        worker: &Worker,
        event: &Event,
        cost: StorageCost,
    ) -> Option<StorageCharge> {
        let scarce_space = worker.shared().free_space.if_scarce();
        match self.quota.charge(cost, scarce_space, Instant::now()) {
            Ok(charge) => Some(charge),
            Err(refusal) => {
                self.note_event(worker, event, EventResult::Refused(refusal.into()));
                let wait = refusal.wait().map(|WaitMillis(wait)| wait.to_string());
                self.outbox.push_message(RelayMessage::Ok {
                    event_id: &event.id,
                    accepted: false,
                    message: &refusal.to_string(),
                    params: wait.as_deref(),
                });
                None
            }
        }
    }

    fn refuse_event(&self, worker: &Worker, event: &Event) -> Option<EventRefusal> {
        let authenticated = self.authenticated_pubkeys();
        if worker.auth().required_to_write && authenticated.is_empty() {
            return Some(EventRefusal::AuthRequired);
        }
        policy::refuse_event(
            &self.limits,
            worker.nips(),
            worker.moderation(),
            authenticated,
            event,
            unix_now(),
        )
        .or_else(|| self.refuse_group_event(worker, event))
    }

    fn refuse_group_event(&self, worker: &Worker, event: &Event) -> Option<EventRefusal> {
        let groups = worker.groups()?;
        if groups::STATE_KINDS.contains(&event.kind) {
            return Some(EventRefusal::Group(GroupRefusal::StateEvent));
        }
        let is_accepted_from_anyone = matches!(event.kind, KIND_CREATE_GROUP | KIND_JOIN_REQUEST);
        let id = match groups::group_id(event, "h") {
            Ok(id) => id?,
            Err(refusal) => return Some(EventRefusal::Group(refusal)),
        };
        if is_accepted_from_anyone || !groups.settled().requires_known_author(id) {
            return None;
        }
        let authenticated = self.authenticated_pubkeys();
        if authenticated.contains(&event.pubkey) {
            return None;
        }
        Some(match Denial::of(authenticated) {
            Denial::AuthRequired => EventRefusal::GroupNotAuthenticated,
            Denial::Restricted => EventRefusal::GroupNotTheAuthor,
        })
    }

    fn refuse_vanish_request(&self, worker: &Worker, request: &Event) -> Option<EventRefusal> {
        let config = &worker.shared().config;
        refuse_vanish_request(config, self.authenticated_pubkeys(), request, unix_now())
    }

    pub fn on_receipt(&mut self, receipt: &Receipt) {
        self.receipts_expected = self.receipts_expected.saturating_sub(1);
        self.awaited_receipts.arrive();
        if self.phase == Phase::Open {
            self.reply_outcome(&receipt.event_id, receipt.result);
        }
    }

    fn reply_outcome(&mut self, event_id: &Id, result: WriteResult) {
        let refusal_message;
        let mut wait = None;
        let (accepted, message) = match result {
            WriteResult::Membership(answer) => {
                wait = answer.wait().map(|WaitMillis(wait)| wait.to_string());
                (answer.is_accepted(), answer.message())
            }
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
                WriteOutcome::Vanished => (
                    false,
                    "blocked: this event was erased by a request to vanish",
                ),
                WriteOutcome::VanishLimitReached => (
                    false,
                    "error: the relay cannot keep more requests to vanish",
                ),
                WriteOutcome::Expired => (false, "invalid: event has expired"),
                WriteOutcome::Full => (false, "error: the relay is out of storage space"),
            },
            WriteResult::Refused(refusal) => {
                refusal_message = refusal.to_string();
                (false, refusal_message.as_str())
            }
            WriteResult::Failed => (false, "error: could not store the event"),
        };
        self.outbox.push_message(RelayMessage::Ok {
            event_id,
            accepted,
            message,
            params: wait.as_deref(),
        });
    }

    pub(super) fn note_event(&self, worker: &Worker, event: &Event, result: EventResult) {
        metrics::count_event(result);
        if let Some(log) = worker.access_log() {
            log.event(self.client, event, result);
        }
    }
}

fn refuse_broadcast_in_group(worker: &Worker, event: &Event) -> Option<EventRefusal> {
    let registry = worker.groups()?.settled();
    if groups::group_id(event, "h") == Ok(None) {
        return None;
    }
    let snapshot = match worker.store().snapshot() {
        Ok(snapshot) => snapshot,
        Err(error) => {
            tracing::error!(%error, "cannot read the stored events of a group");
            return Some(EventRefusal::Group(GroupRefusal::UnknownPrevious));
        }
    };
    let seen = Seen {
        stored: snapshot.stored(),
        registry: &registry,
        author: event.pubkey,
    };
    let circumstances = Circumstances {
        now: unix_now(),
        author_is_relay_member: false,
        stored: &seen,
    };
    let decided = registry.decide(event, &circumstances);
    decided.err().map(EventRefusal::Group)
}
