use std::mem::{Discriminant, discriminant};
use std::sync::{Mutex, PoisonError};

use tokio::time::Instant;

use crate::groups::GroupRefusal;
use crate::metrics::RefusalReason;
use crate::repeated::RepeatedReports;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EventRefusal {
    #[error("auth-required: this relay only accepts events from authenticated users")]
    AuthRequired,
    #[error("invalid: event creation date is too far in the past")]
    TooOld,
    #[error("invalid: event creation date is too far in the future")]
    TooNew,
    #[error("blocked: authentication events are neither stored nor broadcast")]
    AuthEvent,
    #[error("blocked: only the relay itself can publish events of this kind")]
    OnlyFromTheRelay,
    #[error("blocked: only the relay itself can publish events with its own public key")]
    AuthorIsTheRelay,
    #[error("blocked: this event is banned from this relay")]
    EventBanned,
    #[error("blocked: this public key is banned from this relay")]
    PubkeyBanned,
    #[error("restricted: only allowed public keys can write to this relay")]
    PubkeyNotAllowed,
    #[error("blocked: this relay does not accept events of this kind")]
    KindNotAllowed,
    #[error("blocked: this relay does not accept protected events")]
    Protected,
    #[error("blocked: reposts of protected events must not embed the reposted event")]
    ProtectedRepost,
    #[error("auth-required: this event may only be published by its author")]
    AuthorNotAuthenticated,
    #[error("restricted: this event may only be published by its author")]
    NotTheAuthor,
    #[error("auth-required: this relay only accepts application data from authenticated users")]
    AppDataNotAuthenticated,
    #[error("invalid: event content is longer than {max_characters} characters")]
    ContentTooLong {
        characters: usize,
        max_characters: usize,
    },
    #[error("blocked: this relay does not accept events with base64 data URLs")]
    DataUrl,
    #[error("invalid: event has expired")]
    Expired,
    #[error("invalid: no relay tag of the request to vanish names this relay or ALL_RELAYS")]
    NotForThisRelay,
    #[error("{0}")]
    Group(GroupRefusal),
    #[error(
        "auth-required: this group does not exist, or only authenticated authors can write to it"
    )]
    GroupNotAuthenticated,
    #[error("restricted: this group does not exist, or only authenticated authors can write to it")]
    GroupNotTheAuthor,
}

impl EventRefusal {
    pub fn name_in_log(&self) -> &'static str {
        match self {
            Self::AuthRequired => "auth_required",
            Self::TooOld => "created_at_too_old",
            Self::TooNew => "created_at_too_new",
            Self::AuthEvent => "auth_event",
            Self::OnlyFromTheRelay => "only_from_the_relay",
            Self::AuthorIsTheRelay => "author_is_the_relay",
            Self::EventBanned => "event_banned",
            Self::PubkeyBanned => "pubkey_banned",
            Self::PubkeyNotAllowed => "pubkey_not_allowed",
            Self::KindNotAllowed => "kind_not_allowed",
            Self::Protected => "protected",
            Self::ProtectedRepost => "protected_repost",
            Self::AuthorNotAuthenticated => "protected_auth_required",
            Self::NotTheAuthor => "protected_not_the_author",
            Self::AppDataNotAuthenticated => "app_data_auth_required",
            Self::ContentTooLong { .. } => "content_too_long",
            Self::DataUrl => "data_url",
            Self::Expired => "expired",
            Self::NotForThisRelay => "not_for_this_relay",
            Self::Group(refusal) => RefusalReason::from(*refusal).name(),
            Self::GroupNotAuthenticated => "group_auth_required",
            Self::GroupNotTheAuthor => "group_not_the_author",
        }
    }

    pub fn asks_for_authentication(&self) -> bool {
        matches!(
            self,
            Self::AuthRequired
                | Self::AuthorNotAuthenticated
                | Self::AppDataNotAuthenticated
                | Self::GroupNotAuthenticated
        )
    }
}

#[derive(Debug, Default)]
pub struct RefusedEvents {
    reports: Mutex<RepeatedReports<Discriminant<EventRefusal>>>,
}

impl RefusedEvents {
    pub fn report(&self, refusal: &EventRefusal, kind: u16) {
        self.report_at(refusal, kind, Instant::now());
    }

    fn report_at(&self, refusal: &EventRefusal, kind: u16, now: Instant) {
        let due = self
            .reports
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .due(discriminant(refusal), now);
        let Some(unreported) = due else {
            return;
        };
        let (characters, max_characters) = match refusal {
            EventRefusal::ContentTooLong {
                characters,
                max_characters,
            } => (Some(characters), Some(max_characters)),
            _ => (None, None),
        };
        tracing::info!(
            reason = %refusal.name_in_log(),
            kind,
            characters,
            max_characters,
            unreported,
            "refusing events"
        );
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::metrics::RefusalReason;
    use crate::repeated::REPORT_SAME_EVENT_EVERY;
    use crate::test_support::lines_logged_by;

    const ALL: [EventRefusal; 19] = [
        EventRefusal::AuthRequired,
        EventRefusal::TooOld,
        EventRefusal::TooNew,
        EventRefusal::AuthEvent,
        EventRefusal::EventBanned,
        EventRefusal::PubkeyBanned,
        EventRefusal::PubkeyNotAllowed,
        EventRefusal::KindNotAllowed,
        EventRefusal::Protected,
        EventRefusal::ProtectedRepost,
        EventRefusal::AuthorNotAuthenticated,
        EventRefusal::NotTheAuthor,
        EventRefusal::AppDataNotAuthenticated,
        too_long(11),
        EventRefusal::DataUrl,
        EventRefusal::Expired,
        EventRefusal::NotForThisRelay,
        EventRefusal::OnlyFromTheRelay,
        EventRefusal::AuthorIsTheRelay,
    ];

    const fn too_long(characters: usize) -> EventRefusal {
        EventRefusal::ContentTooLong {
            characters,
            max_characters: 10,
        }
    }

    #[test]
    fn 理由の種類ごとに_決まった間隔で_1_行だけ出し_出さなかった数を添える() {
        let refused = RefusedEvents::default();
        let start = Instant::now();
        let just_before = start + REPORT_SAME_EVENT_EVERY - Duration::from_millis(1);
        let later = start + REPORT_SAME_EVENT_EVERY;
        let lines = lines_logged_by(|| {
            refused.report_at(&too_long(11), 1, start);
            refused.report_at(&EventRefusal::DataUrl, 1, start);
            for characters in 12..1000 {
                refused.report_at(&too_long(characters), 30023, just_before);
            }
            refused.report_at(&too_long(5000), 7, later);
            refused.report_at(&too_long(5001), 7, later);
            refused.report_at(&EventRefusal::DataUrl, 0, later);
        });
        assert_eq!(
            lines,
            [
                "INFO refusing events reason=content_too_long kind=1 characters=11 max_characters=10 unreported=0",
                "INFO refusing events reason=data_url kind=1 unreported=0",
                "INFO refusing events reason=content_too_long kind=7 characters=5000 max_characters=10 unreported=988",
                "INFO refusing events reason=data_url kind=0 unreported=0",
            ]
        );
    }

    #[test]
    fn どの理由も_ほかの理由に数えられずに_1_行ずつ出る() {
        let refused = RefusedEvents::default();
        let lines = lines_logged_by(|| {
            for refusal in ALL.iter().chain(&ALL) {
                refused.report(refusal, 1);
            }
        });
        assert_eq!(lines.len(), ALL.len(), "{lines:?}");
        for (line, refusal) in lines.iter().zip(ALL) {
            let reason = format!("reason={} ", refusal.name_in_log());
            assert!(line.contains(&reason), "{line}");
        }
    }

    #[test]
    fn ログの理由の名前は_計測値とアクセスログの理由の名前と一致する() {
        for refusal in ALL {
            assert_eq!(refusal.name_in_log(), RefusalReason::from(&refusal).name());
        }
    }

    #[test]
    fn 複数のスレッドから数えても_合計が合う() {
        const THREADS: usize = 4;
        const REFUSALS_PER_THREAD: usize = 250;
        let refused = RefusedEvents::default();
        std::thread::scope(|scope| {
            for _ in 0..THREADS {
                scope.spawn(|| {
                    for _ in 0..REFUSALS_PER_THREAD {
                        refused.report(&EventRefusal::DataUrl, 1);
                    }
                });
            }
        });
        let later = Instant::now() + REPORT_SAME_EVENT_EVERY;
        let lines = lines_logged_by(|| refused.report_at(&EventRefusal::DataUrl, 1, later));
        let unreported = THREADS * REFUSALS_PER_THREAD - 1;
        assert_eq!(
            lines,
            [format!(
                "INFO refusing events reason=data_url kind=1 unreported={unreported}"
            )]
        );
    }

    #[test]
    fn クライアントに返す文言は_決まった接頭辞で始まり_長さの上限を含む() {
        for refusal in ALL {
            let reply = refusal.to_string();
            let (prefix, _) = reply.split_once(": ").unwrap();
            let known = ["auth-required", "blocked", "invalid", "restricted"];
            assert!(known.contains(&prefix), "{reply}");
            let asks = refusal.asks_for_authentication();
            assert_eq!(asks, prefix == "auth-required", "{reply}");
        }
        assert_eq!(
            too_long(11).to_string(),
            "invalid: event content is longer than 10 characters"
        );
    }
}
