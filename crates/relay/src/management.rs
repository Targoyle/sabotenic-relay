mod authorization;
mod failures;
mod methods;
mod replay;
#[cfg(test)]
mod tests;

use std::convert::Infallible;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use sabotenic_store::Store;
use sabotenic_ws::{BodyLengthError, Request as HttpRequest};
use serde_json::{Value, json};
use tokio::time::Instant;

pub use self::authorization::Authorization;
use self::authorization::{AuthorizationError, Verifier};
use self::failures::FailedAuthorizations;
use self::methods::{Call, Change, List, Request, supported_methods};
use self::replay::UsedAuthorizations;
use crate::client_address::Source;
use crate::config::Config;
use crate::erasure::{Banned, Eraser, has_event_signed_by};
use crate::metrics::ManagementResult;
use crate::moderation::{ChangeError, Key, Moderation, State};
use crate::rate::WaitMillis;
use crate::repeated::RepeatedReports;

pub const JSON_RPC: &str = "application/nostr+json+rpc";
const NOT_A_REQUEST: &str = "body is not a management request";
const BLOCKS_THE_CALLER: &str = "this address is the one you are calling from";
const BANS_THE_RELAY: &str = "this public key is the one of this relay itself";
const BANS_AN_EVENT_OF_THE_RELAY: &str = "this event is signed by the key of this relay itself";
const SIGNER_UNKNOWN: &str =
    "cannot check who signed this event, so nothing was changed; see the log of the relay";
const NOT_SAVED: &str = "cannot save the change, so nothing was changed; see the log of the relay";
const NOT_ERASED: &str = "the ban is in effect, but the relay cannot confirm that the stored events were erased; call this method again";
const USE_NOT_SAVED: &str = "cannot save the use of this authorization, so the list is not returned; see the log of the relay";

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
    #[error("too many failed authorizations; try again in {} seconds", retry_after_secs(*.0))]
    TooManyFailures(WaitMillis),
}

impl CallRefusal {
    pub fn status(self) -> u16 {
        match self {
            Self::ContentType => 415,
            Self::BodyLength(error) => error.status(),
            Self::TooLarge => 413,
            Self::Unauthorized => 401,
            Self::TooManyFailures(_) => 429,
        }
    }

    pub fn retry_after_secs(self) -> Option<u64> {
        match self {
            Self::TooManyFailures(wait) => Some(retry_after_secs(wait)),
            _ => None,
        }
    }
}

fn retry_after_secs(WaitMillis(wait): WaitMillis) -> u64 {
    wait.div_ceil(1000)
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
    failures: Mutex<FailedAuthorizations>,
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
            failures: Mutex::default(),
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
        if let Err(wait) = self.failures().check(source, Instant::now()) {
            self.report(AuthorizationError::TooManyFailures, source);
            return Err(CallRefusal::TooManyFailures(wait));
        }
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
        store: &Store,
    ) -> Outcome {
        let authorization = &call.authorization;
        if let Err(error) = self.use_authorization(authorization, body, now) {
            let refusal = self.refuse(error, source);
            return Outcome::error(refusal.status(), refusal.into(), &refusal.to_string());
        }
        let Ok(request) = serde_json::from_slice::<Request>(body) else {
            return Outcome::error(400, ManagementResult::Invalid, NOT_A_REQUEST);
        };
        let has_membership = self.moderation.has_membership();
        match request.call(has_membership) {
            Ok(Call::SupportedMethods) => Outcome::result(
                ManagementResult::Answered,
                &supported_methods(has_membership),
            ),
            Ok(Call::List(list)) => self.list(list),
            Ok(Call::ListSecrets(list)) => match self.save_last_use(authorization) {
                Ok(()) => self.list(list),
                Err(error) => {
                    tracing::error!(%error, "cannot save the last use of the management API");
                    Outcome::error(500, ManagementResult::ChangeNotSaved, USE_NOT_SAVED)
                }
            },
            Ok(Call::Change(method, change)) => {
                self.change(method, change, authorization, source, eraser, store)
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

    fn list(&self, list: List) -> Outcome {
        let configured_kinds = self.moderation.configured_kinds();
        let listed = self.moderation.read(|state| list(state, configured_kinds));
        Outcome::result(ManagementResult::Answered, &listed)
    }

    fn save_last_use(&self, authorization: &Authorization) -> Result<(), ChangeError<Infallible>> {
        self.moderation.change(|state| {
            note_use(state, authorization);
            Ok(())
        })
    }

    fn change(
        &self,
        method: &'static str,
        change: Change,
        authorization: &Authorization,
        source: Source,
        eraser: &Eraser,
        store: &Store,
    ) -> Outcome {
        let target = change.to_string();
        let blocks_a_source = matches!(change, Change::BlockIp(..));
        let to_erase = change.newly_banned().filter(|_| self.erases_banned_events);
        let saved = self.moderation.change(|state| {
            note_use(state, authorization);
            if let Some(refusal) = self.refuse_harming_the_relay(&change, source, store) {
                return Ok::<_, Infallible>(Err(refusal.to_owned()));
            }
            let mut changed = state.clone();
            let applied = change.apply(&mut changed);
            Ok(applied
                .map(|()| *state = changed)
                .map_err(|error| error.to_string()))
        });
        let (result, answer) = match saved {
            Ok(Ok(())) => match to_erase.map_or(Ok(()), |banned| eraser.erase(banned)) {
                Ok(()) => (ChangeResult::Done, Ok(Value::Bool(true))),
                Err(error) => {
                    tracing::error!(method, %error, "cannot confirm that the banned events were erased");
                    (ChangeResult::NotErased, Err((500, NOT_ERASED.to_owned())))
                }
            },
            Ok(Err(message)) => (ChangeResult::Refused, Err((200, message))),
            Err(error) => {
                tracing::error!(method, %error, "cannot save a change by the management API");
                (ChangeResult::NotSaved, Err((500, NOT_SAVED.to_owned())))
            }
        };
        let mut outcome = match answer {
            Ok(value) => Outcome::result(result.into(), &value),
            Err((status, message)) => Outcome::error(status, result.into(), &message),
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

    fn refuse_harming_the_relay(
        &self,
        change: &Change,
        source: Source,
        store: &Store,
    ) -> Option<&'static str> {
        let blocks = |address| change.blocks(address);
        if source.address().is_some_and(blocks) {
            return Some(BLOCKS_THE_CALLER);
        }
        let banned = change.newly_banned()?;
        let relay = self.moderation.relay()?;
        match banned {
            Banned::Author(pubkey) => (*pubkey.bytes() == relay).then_some(BANS_THE_RELAY),
            Banned::Event(id) => match has_event_signed_by(store, id.bytes(), &relay) {
                Ok(is_from_relay) => is_from_relay.then_some(BANS_AN_EVENT_OF_THE_RELAY),
                Err(error) => {
                    tracing::error!(%id, %error, "cannot read the event to ban");
                    Some(SIGNER_UNKNOWN)
                }
            },
        }
    }

    fn failures(&self) -> MutexGuard<'_, FailedAuthorizations> {
        self.failures.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn refuse(&self, error: AuthorizationError, source: Source) -> CallRefusal {
        if error.is_found_by_hashing_or_verifying() {
            self.failures().count(source, Instant::now());
        }
        self.report(error, source);
        CallRefusal::Unauthorized
    }

    fn report(&self, error: AuthorizationError, source: Source) {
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
    }
}

fn note_use(state: &mut State, authorization: &Authorization) {
    state.last_authorized_at = state.last_authorized_at.max(authorization.created_at);
}

pub fn error_json(message: &str) -> Vec<u8> {
    json!({ "result": null, "error": message })
        .to_string()
        .into_bytes()
}
