use std::sync::Arc;

use sabotenic_proto::{Event, EventError, EventLimits};
use sabotenic_store::{Store, StoreError};

use crate::commands::lines::{Line, LineText};
use crate::config::Config;
use crate::moderation::{Moderation, ModerationError};
use crate::policy;
use crate::proof_of_work::refuse_too_little_work;
use crate::refused_events::EventRefusal;
use crate::vanish_request::{applies_to_this_relay, asks_to_vanish, refuse_vanish_request};

#[derive(Debug, Clone)]
pub struct Limits {
    event: EventLimits,
    of_relay: Option<LimitsOfRelay>,
}

#[derive(Debug, Clone)]
struct LimitsOfRelay {
    config: Config,
    moderation: Arc<Moderation>,
}

impl LimitsOfRelay {
    fn load(config: &Config) -> Result<Self, ModerationError> {
        let mut config = config.clone();
        config.limits.created_at_past_secs = 0;
        let mut without_changes = config.clone();
        without_changes.nips.nip86 = false;
        without_changes.nips.nip43 = false;
        Ok(Self {
            moderation: Arc::new(Moderation::open(&without_changes, None)?),
            config,
        })
    }

    fn refuse(&self, event: &Event, now: u64) -> bool {
        let Config { limits, nips, .. } = &self.config;
        let is_vanish_request = asks_to_vanish(&self.config, event);
        let refusal = match is_vanish_request {
            true => refuse_vanish_request(&self.config, &[], event, now),
            false => policy::refuse_event(limits, nips, &self.moderation, &[], event, now),
        };
        refusal.is_some_and(|refusal| refusal != EventRefusal::Expired)
            || !is_vanish_request
                && refuse_too_little_work(limits.min_pow_difficulty, event).is_some()
    }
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

    pub fn of_relay(config: &Config) -> Result<Self, ModerationError> {
        Ok(Self {
            event: policy::message_limits(config).event,
            of_relay: Some(LimitsOfRelay::load(config)?),
        })
    }

    fn refuse(&self, event: &Event, now: u64) -> bool {
        let limits = self.of_relay.as_ref();
        limits.is_some_and(|limits| limits.refuse(event, now))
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
    pub asks_to_vanish: bool,
}

#[derive(Debug)]
pub struct Checker {
    pub store: Store,
    pub config: Arc<Config>,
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
        let asks_to_vanish = applies_to_this_relay(&self.config, &event, self.now);
        if !asks_to_vanish && self.store.contains(&event.id)? {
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
            asks_to_vanish,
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
