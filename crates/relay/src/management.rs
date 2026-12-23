mod authorization;
mod methods;
mod replay;
#[cfg(test)]
mod tests;

use std::sync::{Arc, Mutex, PoisonError};

use sabotenic_ws::{BodyLengthError, Request as HttpRequest};
use serde_json::{Value, json};
use tokio::time::Instant;

pub use self::authorization::Authorization;
use self::authorization::{AuthorizationError, Verifier};
use self::methods::{Call, Change, Request, supported_methods};
use self::replay::UsedAuthorizations;
use crate::client_address::Source;
use crate::config::Config;
use crate::erasure::Eraser;
use crate::metrics::ManagementResult;
use crate::moderation::{ChangeError, Key, Moderation};
use crate::repeated::RepeatedReports;

pub const JSON_RPC: &str = "application/nostr+json+rpc";
const NOT_A_REQUEST: &str = "body is not a management request";
const BLOCKS_THE_CALLER: &str = "this address is the one you are calling from";
const NOT_SAVED: &str = "cannot save the change, so nothing was changed; see the log of the relay";
const NOT_ERASED: &str = "the ban is in effect, but the relay cannot confirm that the stored events were erased; call this method again";

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CallRefusal {
    #[error("Content-Type must be {JSON_RPC}")]
    ContentType,
    #[error(transparent)]
    BodyLength(#[from] BodyLengthError),
    #[error("body is too large")]
    TooLarge,
    #[error("unauthorized")]
    Unauthorized,
}

impl CallRefusal {
    pub fn status(self) -> u16 {
        match self {
            Self::ContentType => 415,
            Self::BodyLength(error) => error.status(),
            Self::TooLarge => 413,
            Self::Unauthorized => 401,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IncomingCall {
    authorization: Authorization,
    pub head_len: usize,
    pub body_len: usize,
    pub waits_for_permission: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeResult {
    Done,
    Refused,
    NotSaved,
    NotErased,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeRecord {
    pub admin: Key,
    pub method: &'static str,
    pub target: String,
    pub result: ChangeResult,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Outcome {
    pub status: u16,
    pub json: Vec<u8>,
    pub counted_as: ManagementResult,
    pub change: Option<ChangeRecord>,
    pub has_blocked_a_source: bool,
}

impl Outcome {
    fn new(status: u16, counted_as: ManagementResult, json: Vec<u8>) -> Self {
        Self {
            status,
            json,
            counted_as,
            change: None,
            has_blocked_a_source: false,
        }
    }

    fn result(counted_as: ManagementResult, value: &Value) -> Self {
        let json = json!({ "result": value }).to_string().into_bytes();
        Self::new(200, counted_as, json)
    }

    fn error(status: u16, counted_as: ManagementResult, message: &str) -> Self {
        Self::new(status, counted_as, error_json(message))
    }
}

#[derive(Debug)]
pub struct Management {
    moderation: Arc<Moderation>,
    verifier: Verifier,
    max_body_bytes: usize,
    erases_banned_events: bool,
    used: Mutex<UsedAuthorizations>,
    refusals: Mutex<RepeatedReports<AuthorizationError>>,
}

impl Management {
    pub fn new(config: &Config, moderation: Arc<Moderation>) -> Option<Self> {
        let url = config.server.public_url.as_ref()?;
        config.nips.nip86.then(|| Self {
            verifier: Verifier::new(config.management.admins.clone(), url.spellings().to_vec()),
            max_body_bytes: config.management.max_body_bytes,
            erases_banned_events: config.management.erase_banned_events,
            used: Mutex::new(UsedAuthorizations::refusing_until(
                moderation.last_authorized_at(),
            )),
            refusals: Mutex::default(),
            moderation,
        })
    }

    pub fn accept(
        &self,
        request: &HttpRequest<'_>,
        source: Source,
        now: u64,
    ) -> Result<IncomingCall, CallRefusal> {
        if !request.has_media_type(JSON_RPC) {
            return Err(CallRefusal::ContentType);
        }
        let body_len = usize::try_from(request.body_length()?)
            .ok()
            .filter(|len| *len <= self.max_body_bytes)
            .ok_or(CallRefusal::TooLarge)?;
        let authorization = self
            .verifier
            .verify(request, now)
            .map_err(|error| self.refuse(error, source))?;
        Ok(IncomingCall {
            authorization,
            head_len: request.head_len(),
            body_len,
            waits_for_permission: request.expects_continue(),
        })
    }

    pub fn answer(
        &self,
        call: &IncomingCall,
        body: &[u8],
        source: Source,
        now: u64,
        eraser: &Eraser,
    ) -> Outcome {
        let authorization = &call.authorization;
        if let Err(error) = self.use_authorization(authorization, body, now) {
            let refusal = self.refuse(error, source);
            return Outcome::error(refusal.status(), refusal.into(), &refusal.to_string());
        }
        let Ok(request) = serde_json::from_slice::<Request>(body) else {
            return Outcome::error(400, ManagementResult::Invalid, NOT_A_REQUEST);
        };
        match request.call() {
            Ok(Call::SupportedMethods) => {
                Outcome::result(ManagementResult::Answered, &supported_methods())
            }
            Ok(Call::List(list)) => {
                let configured_kinds = self.moderation.configured_kinds();
                let listed = self.moderation.read(|state| list(state, configured_kinds));
                Outcome::result(ManagementResult::Answered, &listed)
            }
            Ok(Call::Change(method, change)) => {
                self.change(method, change, authorization, source, eraser)
            }
            Err(error) => Outcome::error(200, ManagementResult::Invalid, &error.to_string()),
        }
    }

    fn use_authorization(
        &self,
        authorization: &Authorization,
        body: &[u8],
        now: u64,
    ) -> Result<(), AuthorizationError> {
        if !authorization.covers(body) {
            return Err(AuthorizationError::Body);
        }
        self.used
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .use_once(authorization, now)
            .then_some(())
            .ok_or(AuthorizationError::Used)
    }

    fn change(
        &self,
        method: &'static str,
        change: Change,
        authorization: &Authorization,
        source: Source,
        eraser: &Eraser,
    ) -> Outcome {
        let target = change.to_string();
        let blocks_the_caller = source
            .address()
            .is_some_and(|address| change.blocks(address));
        let blocks_a_source = matches!(change, Change::BlockIp(..));
        let to_erase = change.newly_banned().filter(|_| self.erases_banned_events);
        let changed = if blocks_the_caller {
            Err((ChangeResult::Refused, BLOCKS_THE_CALLER.to_owned()))
        } else {
            self.moderation
                .change(|state| {
                    state.last_authorized_at =
                        state.last_authorized_at.max(authorization.created_at);
                    change.apply(state)
                })
                .map_err(|error| match error {
                    ChangeError::Refused(error) => (ChangeResult::Refused, error.to_string()),
                    ChangeError::NotSaved(error) => {
                        tracing::error!(method, %error, "cannot save a change by the management API");
                        (ChangeResult::NotSaved, NOT_SAVED.to_owned())
                    }
                })
                .and_then(|()| {
                    to_erase.map_or(Ok(()), |banned| eraser.erase(banned))
                        .map_err(|error| {
                            tracing::error!(method, %error, "cannot confirm that the banned events were erased");
                            (ChangeResult::NotErased, NOT_ERASED.to_owned())
                        })
                })
        };
        let (result, mut outcome) = match changed {
            Ok(()) => {
                let done = ChangeResult::Done;
                (done, Outcome::result(done.into(), &Value::Bool(true)))
            }
            Err((result, message)) => {
                let status = match result {
                    ChangeResult::NotSaved | ChangeResult::NotErased => 500,
                    ChangeResult::Done | ChangeResult::Refused => 200,
                };
                (result, Outcome::error(status, result.into(), &message))
            }
        };
        let admin = authorization.admin;
        tracing::info!(%admin, %source, method, ?target, ?result, "change by the management API");
        outcome.has_blocked_a_source = blocks_a_source && result == ChangeResult::Done;
        outcome.change = Some(ChangeRecord {
            admin,
            method,
            target,
            result,
        });
        outcome
    }

    fn refuse(&self, error: AuthorizationError, source: Source) -> CallRefusal {
        tracing::debug!(%source, reason = %error, "refused a call of the management API");
        let due = self
            .refusals
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .due(error, Instant::now());
        if let Some(unreported) = due {
            tracing::warn!(
                %source,
                reason = %error,
                unreported,
                "refusing calls of the management API without valid authorization"
            );
        }
        CallRefusal::Unauthorized
    }
}

pub fn error_json(message: &str) -> Vec<u8> {
    json!({ "result": null, "error": message })
        .to_string()
        .into_bytes()
}
