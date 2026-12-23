use sabotenic_proto::Event;
use tokio::time::Instant;

use super::{Session, Submission};
use crate::access_log::EventResult;
use crate::clock::unix_now;
use crate::flow::{EventBody, LiveEvent};
use crate::membership::MembershipRequest;
use crate::metrics::RefusalReason;
use crate::worker::Worker;

const NOT_AUTHENTICATED: EventResult = EventResult::Refused(RefusalReason::MembershipAuthRequired);

impl Session {
    pub(super) fn on_membership_request(
        &mut self,
        worker: &Worker,
        event: Event,
        message_len: usize,
        request: MembershipRequest,
        received_at: Instant,
    ) -> Option<Submission> {
        if !self.authenticated_pubkeys().contains(&event.pubkey) {
            self.note_event(worker, &event, NOT_AUTHENTICATED);
            let reason = "only the public key itself can ask to join or leave";
            let message = self.deny(worker, reason);
            self.reply_ok(&event, false, &message);
            return None;
        }
        let max_secs = worker.auth().max_clock_skew_secs;
        if let Err(error) = request.check(&event, unix_now(), max_secs) {
            self.note_event(worker, &event, EventResult::Refused(error.into()));
            self.reply_ok(&event, false, &error.to_string());
            return None;
        }
        let mut json = Vec::with_capacity(message_len);
        if let Err(error) = event.verify_and_write_json(&mut json) {
            self.note_event(worker, &event, error.into());
            self.reply_ok(&event, false, &format!("invalid: {error}"));
            return None;
        }
        let cost = request.cost_of_recording(&event);
        let charge = self.charge_for_storing(worker, &event, cost)?;
        let body = EventBody::from_json(json, worker.send_memory());
        self.receipts_expected += 1;
        self.awaited_receipts.expect(received_at);
        Some(Submission::Membership(LiveEvent { event, body }, charge))
    }
}
