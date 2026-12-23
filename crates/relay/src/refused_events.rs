use std::mem::{Discriminant, discriminant};
use std::sync::{Mutex, PoisonError};

use tokio::time::Instant;

use crate::repeated::RepeatedReports;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EventRefusal {
    #[error("invalid: event creation date is too far in the past")]
    TooOld,
    #[error("invalid: event creation date is too far in the future")]
    TooNew,
    #[error("blocked: this relay does not accept events of this kind")]
    KindNotAllowed,
    #[error("blocked: this relay does not accept protected events")]
    Protected,
    #[error("invalid: event content is longer than {max_characters} characters")]
    ContentTooLong {
        characters: usize,
        max_characters: usize,
    },
    #[error("blocked: this relay does not accept events with base64 data URLs")]
    DataUrl,
    #[error("invalid: event has expired")]
    Expired,
}

impl EventRefusal {
    pub fn name_in_log(&self) -> &'static str {
        match self {
            Self::TooOld => "created_at_too_old",
            Self::TooNew => "created_at_too_new",
            Self::KindNotAllowed => "kind_not_allowed",
            Self::Protected => "protected",
            Self::ContentTooLong { .. } => "content_too_long",
            Self::DataUrl => "data_url",
            Self::Expired => "expired",
        }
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
    use std::io::{self, Write};
    use std::sync::Arc;
    use std::time::Duration;

    use super::*;
    use crate::repeated::REPORT_SAME_EVENT_EVERY;

    const ALL: [EventRefusal; 7] = [
        EventRefusal::TooOld,
        EventRefusal::TooNew,
        EventRefusal::KindNotAllowed,
        EventRefusal::Protected,
        too_long(11),
        EventRefusal::DataUrl,
        EventRefusal::Expired,
    ];

    const fn too_long(characters: usize) -> EventRefusal {
        EventRefusal::ContentTooLong {
            characters,
            max_characters: 10,
        }
    }

    #[derive(Clone, Default)]
    struct Written(Arc<Mutex<Vec<u8>>>);

    impl Write for Written {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().write(bytes)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn lines_logged_by(run: impl FnOnce()) -> Vec<String> {
        let written = Written::default();
        let writer = written.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_ansi(false)
            .with_target(false)
            .without_time()
            .finish();
        tracing::subscriber::with_default(subscriber, run);
        let bytes = written.0.lock().unwrap().clone();
        let text = String::from_utf8(bytes).unwrap();
        text.lines().map(|line| line.trim().to_owned()).collect()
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
            assert!(
                reply.starts_with("invalid: ") || reply.starts_with("blocked: "),
                "{reply}"
            );
        }
        assert_eq!(
            too_long(11).to_string(),
            "invalid: event content is longer than 10 characters"
        );
    }
}
