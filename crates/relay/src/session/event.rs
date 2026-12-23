use sabotenic_proto::{Event, Id, KindClass, RelayMessage, classify};
use sabotenic_store::WriteOutcome;
use tokio::time::Instant;

use super::{Phase, Session, Submission};
use crate::access_log::EventResult;
use crate::clock::unix_now;
use crate::flow::{EventBody, LiveEvent, Receipt, WriteResult};
use crate::policy;
use crate::proof_of_work::refuse_too_little_work;
use crate::quota::{StorageCharge, StorageCost};
use crate::rate::WaitMillis;
use crate::refused_events::EventRefusal;
use crate::worker::Worker;

impl Session {
    pub(super) fn on_event(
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
        if let Some(refusal) = self.refuse_event(worker, &event) {
            if refusal.asks_for_authentication() {
                self.challenge_if_unsent(worker);
            }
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
        let is_readable = self.viewer.can_read(&event);
        if !is_readable && self.refuse_wrong_signature(worker, &event) {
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
        if is_readable && self.refuse_wrong_signature(worker, &event) {
            return None;
        }

        let body = EventBody::from_json(json, worker.send_memory());
        if classify(event.kind) == KindClass::Ephemeral {
            self.note_event(worker, &event, EventResult::Broadcast);
            self.reply_outcome(&event.id, WriteResult::Decided(WriteOutcome::Ephemeral));
            return Some(Submission::Broadcast(LiveEvent { event, body }));
        }
        let charge = self.charge_for_storing(worker, &event, body.json())?;
        self.receipts_expected += 1;
        Some(Submission::Write(LiveEvent { event, body }, charge))
    }

    fn refuse_wrong_signature(&mut self, worker: &Worker, event: &Event) -> bool {
        let Err(error) = event.verify_signature_of_claimed_id() else {
            return false;
        };
        self.note_event(worker, event, error.into());
        self.reply_ok(event, false, &format!("invalid: {error}"));
        true
    }

    fn charge_for_storing(
        &mut self,
        worker: &Worker,
        event: &Event,
        json: &[u8],
    ) -> Option<StorageCharge> {
        let cost = StorageCost::of(event, json);
        let scarce_space = worker.shared().free_space.if_scarce();
        match self.quota.charge(cost, scarce_space, Instant::now()) {
            Ok(charge) => Some(charge),
            Err(refusal) => {
                self.note_event(worker, event, EventResult::Refused(refusal.name_in_log()));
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
    }

    pub fn on_receipt(&mut self, receipt: &Receipt) {
        self.receipts_expected = self.receipts_expected.saturating_sub(1);
        if self.phase == Phase::Open {
            self.reply_outcome(&receipt.event_id, receipt.result);
        }
    }

    fn reply_outcome(&mut self, event_id: &Id, result: WriteResult) {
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

    fn note_event(&self, worker: &Worker, event: &Event, result: EventResult) {
        if let Some(log) = worker.access_log() {
            log.event(self.client, event, result);
        }
    }
}
