use std::fmt::{self, Display, Formatter};
use std::sync::Arc;

use sabotenic_proto::{Event, KIND_AUTHENTICATION, Pubkey, RelayMessage, VerifyError, hex};
use sabotenic_store::Viewer;
use tokio::time::Instant;

use super::Session;
use crate::clock::unix_now;
use crate::config::Config;
use crate::metrics::{self, AuthenticationFailure};
use crate::rate::WaitMillis;
use crate::worker::Worker;

const CHALLENGE_BYTES: usize = 16;
const CHALLENGE_TAG: &str = "challenge";
const RELAY_TAG: &str = "relay";

#[derive(Debug, Default)]
pub(super) struct Authentication {
    challenge: Option<String>,
    pubkeys: Arc<[Pubkey]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Denial {
    AuthRequired,
    Restricted,
}

impl Denial {
    pub fn of(authenticated: &[Pubkey]) -> Self {
        match authenticated {
            [] => Self::AuthRequired,
            _ => Self::Restricted,
        }
    }
}

impl Display for Denial {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::AuthRequired => "auth-required",
            Self::Restricted => "restricted",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
enum AuthRefusal {
    #[error("error: authentication is not supported")]
    NotSupported,
    #[error("error: the relay could not create a challenge")]
    NoChallenge,
    #[error(
        "invalid: authentication event must be of kind {}",
        KIND_AUTHENTICATION
    )]
    WrongKind,
    #[error(
        "invalid: authentication event creation date is too far off from the current time (at most {max_secs} seconds)"
    )]
    WrongTime { max_secs: u64 },
    #[error("invalid: `challenge` tag does not match the challenge sent on this connection")]
    WrongChallenge,
    #[error("invalid: `relay` tag does not match the URL of this relay")]
    WrongRelay,
    #[error("error: too many authenticated public keys on this connection (at most {max})")]
    TooManyPubkeys { max: usize },
    #[error("invalid: {0}")]
    Unverified(#[from] VerifyError),
}

impl AuthRefusal {
    fn label(self) -> AuthenticationFailure {
        match self {
            Self::NotSupported => AuthenticationFailure::NotSupported,
            Self::NoChallenge => AuthenticationFailure::NoChallenge,
            Self::WrongKind => AuthenticationFailure::WrongKind,
            Self::WrongTime { .. } => AuthenticationFailure::WrongTime,
            Self::WrongChallenge => AuthenticationFailure::WrongChallenge,
            Self::WrongRelay => AuthenticationFailure::WrongRelay,
            Self::TooManyPubkeys { .. } => AuthenticationFailure::TooManyPubkeys,
            Self::Unverified(error) => error.into(),
        }
    }
}

impl Authentication {
    fn accept(&mut self, config: &Config, event: &Event, now: u64) -> Result<(), AuthRefusal> {
        let public_url = config.server.public_url.as_ref();
        let Some(public_url) = public_url.filter(|_| config.nips.nip42) else {
            return Err(AuthRefusal::NotSupported);
        };
        if event.kind != KIND_AUTHENTICATION {
            return Err(AuthRefusal::WrongKind);
        }
        let max_secs = config.auth.max_clock_skew_secs;
        if event.created_at.abs_diff(now) > max_secs {
            return Err(AuthRefusal::WrongTime { max_secs });
        }
        let Some(challenge) = &self.challenge else {
            return Err(AuthRefusal::NoChallenge);
        };
        if event.tag_value(CHALLENGE_TAG) != Some(challenge) {
            return Err(AuthRefusal::WrongChallenge);
        }
        let names_this_relay = |url| public_url.matches(url);
        if !event.tag_value(RELAY_TAG).is_some_and(names_this_relay) {
            return Err(AuthRefusal::WrongRelay);
        }
        let is_known = self.pubkeys.contains(&event.pubkey);
        let max = config.auth.max_pubkeys_per_connection;
        if !is_known && self.pubkeys.len() >= max {
            return Err(AuthRefusal::TooManyPubkeys { max });
        }
        event.verify(&mut Vec::new())?;
        if !is_known {
            let known = self.pubkeys.iter().copied();
            self.pubkeys = known.chain([event.pubkey]).collect();
        }
        Ok(())
    }
}

impl Session {
    pub fn authenticated_pubkeys(&self) -> &Arc<[Pubkey]> {
        &self.authentication.pubkeys
    }

    pub fn challenge_if_unsent(&mut self, worker: &Worker) {
        if !worker.nips().nip42 || self.authentication.challenge.is_some() {
            return;
        }
        match new_challenge() {
            Ok(challenge) => {
                self.outbox.push_message(RelayMessage::Auth {
                    challenge: &challenge,
                });
                self.authentication.challenge = Some(challenge);
            }
            Err(error) => tracing::error!(%error, "cannot create an authentication challenge"),
        }
    }

    pub(super) fn has_sent_challenge(&mut self, worker: &Worker) -> bool {
        self.challenge_if_unsent(worker);
        self.authentication.challenge.is_some()
    }

    pub(super) fn deny(&mut self, worker: &Worker, reason: &str) -> String {
        let denial = Denial::of(self.authenticated_pubkeys());
        if denial == Denial::AuthRequired {
            self.challenge_if_unsent(worker);
        }
        format!("{denial}: {reason}")
    }

    pub(super) fn refuse_unauthenticated_reading(&mut self, worker: &Worker) -> Option<String> {
        let is_refused = worker.auth().required_to_read && self.authenticated_pubkeys().is_empty();
        is_refused.then(|| self.deny(worker, "this relay only serves authenticated users"))
    }

    pub(super) fn on_auth(&mut self, worker: &Worker, event: &Event) {
        if let Err(WaitMillis(wait)) = self.req_rate.take(Instant::now()) {
            self.note_auth(
                worker,
                Some(&event.pubkey),
                Err(AuthenticationFailure::RateLimited),
            );
            self.outbox.push_message(RelayMessage::Ok {
                event_id: &event.id,
                accepted: false,
                message: "rate-limited: too many requests",
                params: Some(&wait.to_string()),
            });
            return;
        }
        let config = &worker.shared().config;
        let result = self.authentication.accept(config, event, unix_now());
        self.note_auth(
            worker,
            Some(&event.pubkey),
            result.map_err(AuthRefusal::label),
        );
        match result {
            Ok(()) => {
                self.viewer =
                    Viewer::new(worker.read_rules().clone(), self.authenticated_pubkeys());
                self.reply_ok(event, true, "");
            }
            Err(refusal) => self.reply_ok(event, false, &refusal.to_string()),
        }
    }

    pub(super) fn note_malformed_auth(&self, worker: &Worker) {
        self.note_auth(worker, None, Err(AuthenticationFailure::Malformed));
    }

    fn note_auth(
        &self,
        worker: &Worker,
        pubkey: Option<&Pubkey>,
        result: Result<(), AuthenticationFailure>,
    ) {
        metrics::count_authentication(result);
        if let Some(log) = worker.access_log() {
            let result = result.map_err(AuthenticationFailure::name);
            log.auth(self.client, pubkey, result);
        }
    }
}

fn new_challenge() -> Result<String, getrandom::Error> {
    let mut random = [0; CHALLENGE_BYTES];
    getrandom::fill(&mut random)?;
    Ok(hex::encode(&random))
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use sabotenic_proto::signing::SigningKey;

    use super::*;

    const NOW: u64 = 1_700_000_000;
    const MAX_SKEW: u64 = 600;
    const URL: &str = "wss://relay.example/";

    fn config(max_pubkeys: usize) -> Config {
        Config::from_toml(&format!(
            "[nips]\nnip42 = true\n[server]\npublic_url = \"{URL}\"\n\
             [auth]\nmax_pubkeys_per_connection = {max_pubkeys}\nmax_clock_skew_secs = {MAX_SKEW}\n"
        ))
        .unwrap()
    }

    fn challenged() -> Authentication {
        Authentication {
            challenge: Some("expected".to_owned()),
            ..Authentication::default()
        }
    }

    fn signed(seed: u64, created_at: u64, kind: u16, tags: &[&[&str]]) -> Event {
        let tags = tags
            .iter()
            .map(|tag| tag.iter().map(|&element| element.to_owned()).collect())
            .collect();
        SigningKey::from_seed(seed).sign_event(created_at, kind, tags, "")
    }

    fn answer(seed: u64) -> Event {
        signed(
            seed,
            NOW,
            KIND_AUTHENTICATION,
            &[&["relay", URL], &["challenge", "expected"]],
        )
    }

    #[test]
    fn challenge_は_128_ビットの_16_進数で_毎回異なる() {
        let challenges: HashSet<_> = (0..100).map(|_| new_challenge().unwrap()).collect();
        assert_eq!(challenges.len(), 100);
        for challenge in challenges {
            assert!(hex::decode::<16>(challenge.as_bytes()).is_some());
        }
    }

    #[test]
    fn 時刻のずれは過去も未来も上限ちょうどまで許す() {
        let at = |created_at| {
            let tags: [&[&str]; 2] = [&["relay", URL], &["challenge", "expected"]];
            let event = signed(1, created_at, KIND_AUTHENTICATION, &tags);
            challenged().accept(&config(1), &event, NOW)
        };
        let too_far = Err(AuthRefusal::WrongTime { max_secs: MAX_SKEW });
        for created_at in [NOW - MAX_SKEW, NOW, NOW + MAX_SKEW] {
            assert_eq!(at(created_at), Ok(()), "{created_at}");
        }
        for created_at in [0, NOW - MAX_SKEW - 1, NOW + MAX_SKEW + 1, u64::MAX] {
            assert_eq!(at(created_at), too_far, "{created_at}");
        }
    }

    #[test]
    fn challenge_と_relay_のタグは_最初の_1_つだけを照合する() {
        let relay = &["relay", URL][..];
        let challenge = &["challenge", "expected"][..];
        let with = |tags: &[&[&str]]| {
            let event = signed(1, NOW, KIND_AUTHENTICATION, tags);
            challenged().accept(&config(1), &event, NOW)
        };
        let other_relay = &["relay", "wss://other.example/"][..];
        for tags in [
            &[relay, challenge][..],
            &[challenge, relay],
            &[&["t", "x"], challenge, relay, other_relay],
            &[
                &["challenge", "expected", "x"],
                &["relay", "WSS://Relay.Example:443"],
            ],
        ] {
            assert_eq!(with(tags), Ok(()), "{tags:?}");
        }
        for tags in [
            &[relay][..],
            &[relay, &["challenge"]],
            &[relay, &["challenge", ""]],
            &[relay, &["challenge", "Expected"]],
            &[relay, &["challenge", "other"], challenge],
        ] {
            assert_eq!(with(tags), Err(AuthRefusal::WrongChallenge), "{tags:?}");
        }
        for tags in [
            &[challenge][..],
            &[challenge, &["relay"]],
            &[challenge, &["relay", ""]],
            &[challenge, &["relay", "relay.example"]],
            &[challenge, &["relay", "ws://relay.example/"]],
            &[challenge, other_relay, relay],
        ] {
            assert_eq!(with(tags), Err(AuthRefusal::WrongRelay), "{tags:?}");
        }
    }

    #[test]
    fn 処理コストの小さい確認から順に行い_id_と署名は最後に検証する() {
        let config = config(1);
        let tags: [&[&str]; 2] = [&["relay", "x"], &["challenge", "x"]];
        let mut event = signed(1, NOW - MAX_SKEW - 1, 1, &tags);
        event.id = [0; 32];
        event.sig = [0; 64];
        let mut authentication = Authentication {
            challenge: None,
            pubkeys: [[9; 32]].into(),
        };
        let mut refusal = |event: &Event, challenge: Option<&str>| {
            authentication.challenge = challenge.map(str::to_owned);
            authentication.accept(&config, event, NOW).unwrap_err()
        };
        assert_eq!(refusal(&event, None), AuthRefusal::WrongKind);
        event.kind = KIND_AUTHENTICATION;
        let too_far = AuthRefusal::WrongTime { max_secs: MAX_SKEW };
        assert_eq!(refusal(&event, None), too_far);
        event.created_at = NOW;
        assert_eq!(refusal(&event, None), AuthRefusal::NoChallenge);
        assert_eq!(refusal(&event, Some("y")), AuthRefusal::WrongChallenge);
        assert_eq!(refusal(&event, Some("x")), AuthRefusal::WrongRelay);
        event.tags[0][1] = URL.to_owned();
        let too_many = AuthRefusal::TooManyPubkeys { max: 1 };
        assert_eq!(refusal(&event, Some("x")), too_many);

        let mut unsigned = answer(1);
        unsigned.sig = [0; 64];
        let refusal = |event: &Event| challenged().accept(&config, event, NOW).unwrap_err();
        let unverified = AuthRefusal::Unverified;
        let bad_signature = unverified(VerifyError::InvalidSignature);
        assert_eq!(refusal(&unsigned), bad_signature);
        unsigned.id = [0; 32];
        assert_eq!(refusal(&unsigned), unverified(VerifyError::IdMismatch));
    }

    #[test]
    fn 認証した公開鍵は上限まで増え_同じ公開鍵は数えず_渡した値は変わらない() {
        let config = config(2);
        let mut authentication = challenged();
        let [first, second, third] = [1, 2, 3].map(answer);
        assert_eq!(authentication.accept(&config, &first, NOW), Ok(()));
        let shared = Arc::clone(&authentication.pubkeys);
        assert_eq!(authentication.accept(&config, &first, NOW), Ok(()));
        assert!(Arc::ptr_eq(&shared, &authentication.pubkeys));

        assert_eq!(authentication.accept(&config, &second, NOW), Ok(()));
        assert_eq!(*shared, [first.pubkey]);
        assert_eq!(*authentication.pubkeys, [first.pubkey, second.pubkey]);

        let too_many = Err(AuthRefusal::TooManyPubkeys { max: 2 });
        assert_eq!(authentication.accept(&config, &third, NOW), too_many);
        assert_eq!(authentication.accept(&config, &second, NOW), Ok(()));
        let forged = Event {
            sig: third.sig,
            ..first
        };
        assert!(authentication.accept(&config, &forged, NOW).is_err());
        assert_eq!(authentication.pubkeys.len(), 2);
    }

    #[test]
    fn 無効なら_正しい認証も未対応として拒否する() {
        let mut config = config(1);
        config.nips.nip42 = false;
        assert_eq!(
            challenged().accept(&config, &answer(1), NOW),
            Err(AuthRefusal::NotSupported)
        );
    }

    #[test]
    fn 拒否の接頭辞は_認証済みの公開鍵の有無で決まる() {
        assert_eq!(Denial::of(&[]).to_string(), "auth-required");
        assert_eq!(Denial::of(&[[1; 32]]).to_string(), "restricted");
    }
}
