use sabotenic_proto::{Event, EventError, EventLimits};
use sabotenic_store::{Store, StoreError};

use crate::commands::lines::{Line, LineText};
use crate::config::{self, Config, Nips};
use crate::policy;
use crate::proof_of_work::refuse_too_little_work;
use crate::refused_events::EventRefusal;

#[derive(Debug, Clone)]
pub struct Limits {
    event: EventLimits,
    of_relay: Option<(config::Limits, Nips)>,
}

impl Limits {
    pub fn least() -> Self {
        Self {
            event: EventLimits {
                max_bytes: usize::MAX,
                max_tags: usize::MAX,
                max_tag_elements: usize::MAX,
                max_total_tag_elements: usize::MAX,
            },
            of_relay: None,
        }
    }

    pub fn of_relay(config: &Config) -> Self {
        let limits = config::Limits {
            created_at_past_secs: 0,
            ..config.limits.clone()
        };
        Self {
            event: policy::message_limits(config).event,
            of_relay: Some((limits, config.nips.clone())),
        }
    }

    fn refuse(&self, event: &Event, now: u64) -> bool {
        self.of_relay.as_ref().is_some_and(|(limits, nips)| {
            let refusal = policy::refuse_event(limits, nips, event, now);
            refusal.is_some_and(|refusal| refusal != EventRefusal::Expired)
                || refuse_too_little_work(limits.min_pow_difficulty, event).is_some()
        })
    }
}

#[derive(Debug)]
pub enum Checked {
    Valid(ValidEvent),
    AlreadyStored,
    RefusedByLimits,
    Invalid { line: u64, reason: String },
}

#[derive(Debug)]
pub struct ValidEvent {
    pub line: u64,
    pub event: Event,
    pub json: Vec<u8>,
}

#[derive(Debug)]
pub struct Checker {
    pub store: Store,
    pub limits: Limits,
    pub max_line_bytes: usize,
    pub now: u64,
}

impl Checker {
    pub fn check(&self, line: Line) -> Result<Checked, StoreError> {
        let invalid = |reason: String| {
            Ok(Checked::Invalid {
                line: line.number,
                reason,
            })
        };
        let LineText::Whole(text) = line.text else {
            let max = self.max_line_bytes;
            return invalid(format!("the line is longer than {max} bytes"));
        };
        let event = match Event::from_json(&text, &self.limits.event) {
            Ok(event) => event,
            Err(error) if is_about_limits(error) => return Ok(Checked::RefusedByLimits),
            Err(error) => return invalid(error.to_string()),
        };
        let mut json = Vec::with_capacity(text.len());
        if let Err(error) = event.verify_id_and_write_json(&mut json) {
            return invalid(error.to_string());
        }
        if self.store.contains(&event.id)? {
            return Ok(Checked::AlreadyStored);
        }
        if let Err(error) = event.verify_signature_of_claimed_id() {
            return invalid(error.to_string());
        }
        if self.limits.refuse(&event, self.now) {
            return Ok(Checked::RefusedByLimits);
        }
        Ok(Checked::Valid(ValidEvent {
            line: line.number,
            event,
            json,
        }))
    }
}

fn is_about_limits(error: EventError) -> bool {
    matches!(
        error,
        EventError::TooLarge { .. }
            | EventError::TooManyTags { .. }
            | EventError::TooManyTagElements { .. }
            | EventError::TooManyTotalTagElements { .. }
    )
}
