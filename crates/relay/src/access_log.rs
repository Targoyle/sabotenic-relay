mod day_files;
mod omission;
mod recorder;
mod text;
mod utc;

use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};

use sabotenic_geoip::CountryCode;
use sabotenic_proto::{Event, Id, Pubkey, VerifyError, hex};
use sabotenic_store::WriteOutcome;
use serde::{Deserialize, Serialize, Serializer};
use tokio::time::Instant;

use self::day_files::DayFiles;
use self::omission::{LineLimiter, Omission, text_of};
pub use self::recorder::Recorder;
use self::recorder::SizeLimit;
use self::text::{OneLine, shortened};
use self::utc::{Day, UtcTime};
use crate::admission::SourceKey;
use crate::client_address::Source;
use crate::clock::Clock;
use crate::config;
use crate::flow::{Client, WriteResult};
use crate::handshake::Visit;
use crate::management::{ChangeRecord, ChangeResult};
use crate::membership::MembershipAnswer;
use crate::metrics::{self, RefusalReason};
use crate::rate::RateLimit;

const QUEUE_LINES: usize = 8192;
const USUAL_LINE_BYTES: usize = 384;
const DROPPED: &str = "dropped";
const OMITTED: &str = "omitted";
const FULL: &str = "full";

#[derive(Debug, thiserror::Error)]
#[error("cannot use the access log folder ({path}): {source}")]
pub struct AccessLogError {
    path: PathBuf,
    source: io::Error,
}

#[derive(Debug, Clone)]
pub struct AccessLog {
    lines: SyncSender<Line>,
    lost: Arc<AtomicU64>,
    limiter: LineLimiter,
    clock: Clock,
    records_queries: bool,
}

#[derive(Debug)]
struct Line {
    day: Day,
    json: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventResult {
    Stored,
    Replaced,
    Duplicate,
    Broadcast,
    Joined,
    Left,
    Refused(RefusalReason),
    Failed,
}

impl EventResult {
    pub const RATE_LIMITED: Self = Self::Refused(RefusalReason::RateLimited);
    pub const TOO_LITTLE_WORK: Self = Self::Refused(RefusalReason::ProofOfWork);
    pub const MALFORMED: Self = Self::Refused(RefusalReason::Malformed);

    fn name(self) -> &'static str {
        match self {
            Self::Stored => "stored",
            Self::Replaced => "replaced",
            Self::Duplicate => "duplicate",
            Self::Broadcast => "broadcast",
            Self::Joined => "joined",
            Self::Left => "left",
            Self::Refused(_) => "refused",
            Self::Failed => "failed",
        }
    }

    fn is_always_recorded(self) -> bool {
        matches!(
            self,
            Self::Stored | Self::Replaced | Self::Joined | Self::Left
        )
    }

    fn reason(self) -> Option<&'static str> {
        match self {
            Self::Refused(reason) => Some(reason.name()),
            _ => None,
        }
    }
}

impl From<WriteResult> for EventResult {
    fn from(result: WriteResult) -> Self {
        match result {
            WriteResult::Decided(outcome) => match outcome {
                WriteOutcome::Stored => Self::Stored,
                WriteOutcome::Replaced => Self::Replaced,
                WriteOutcome::Duplicate => Self::Duplicate,
                WriteOutcome::Ephemeral => Self::Broadcast,
                WriteOutcome::Superseded => Self::Refused(RefusalReason::Superseded),
                WriteOutcome::Deleted => Self::Refused(RefusalReason::Deleted),
                WriteOutcome::Vanished => Self::Refused(RefusalReason::Vanished),
                WriteOutcome::VanishLimitReached => Self::Refused(RefusalReason::VanishLimit),
                WriteOutcome::Expired => Self::Refused(RefusalReason::Expired),
                WriteOutcome::Full => Self::Refused(RefusalReason::StorageFull),
            },
            WriteResult::Refused(refusal) => Self::Refused((&refusal).into()),
            WriteResult::Membership(answer) => answer.into(),
            WriteResult::Failed => Self::Failed,
        }
    }
}

impl From<MembershipAnswer> for EventResult {
    fn from(answer: MembershipAnswer) -> Self {
        match answer {
            MembershipAnswer::Joined => Self::Joined,
            MembershipAnswer::Left => Self::Left,
            MembershipAnswer::AlreadyMember | MembershipAnswer::NotAMember => Self::Duplicate,
            MembershipAnswer::WrongClaim => Self::Refused(RefusalReason::WrongClaim),
            MembershipAnswer::Banned => Self::Refused(RefusalReason::PubkeyBanned),
            MembershipAnswer::Full => Self::Refused(RefusalReason::MemberListFull),
            MembershipAnswer::TooManyWrongClaims(_)
            | MembershipAnswer::TooManyJoins(_)
            | MembershipAnswer::TooManyChanges(_) => Self::RATE_LIMITED,
            MembershipAnswer::NotSaved => Self::Failed,
        }
    }
}

impl From<VerifyError> for EventResult {
    fn from(error: VerifyError) -> Self {
        Self::Refused(error.into())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum QueryVerb {
    Req,
    Count,
    Close,
    #[serde(rename = "NEG-OPEN")]
    NegOpen,
    #[serde(rename = "NEG-CLOSE")]
    NegClose,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Received {
    pub events: u64,
    pub queries: u64,
}

#[derive(Debug, Serialize)]
struct Record<'a, D> {
    #[serde(serialize_with = "as_text")]
    t: UtcTime,
    e: &'static str,
    #[serde(serialize_with = "as_text_if_known")]
    #[serde(skip_serializing_if = "Option::is_none")]
    src: Option<Source>,
    #[serde(flatten)]
    details: &'a D,
}

#[derive(Debug, Serialize)]
struct Http {
    #[serde(skip_serializing_if = "Option::is_none")]
    method: Option<String>,
    status: u16,
    #[serde(flatten)]
    visitor: Visitor,
}

#[derive(Debug, Serialize)]
pub struct Visitor {
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ua: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    origin: Option<String>,
    #[serde(serialize_with = "as_text_if_known")]
    #[serde(skip_serializing_if = "Option::is_none")]
    country: Option<CountryCode>,
}

impl From<&Visit<'_>> for Visitor {
    fn from(visit: &Visit<'_>) -> Self {
        let request = visit.request.as_ref();
        Self {
            path: request.map(|request| shortened(request.path.as_bytes())),
            ua: request.and_then(|request| request.user_agent.map(shortened)),
            origin: request.and_then(|request| request.origin.map(shortened)),
            country: visit.country,
        }
    }
}

#[derive(Debug, Serialize)]
struct OfConnection<D> {
    conn: u64,
    worker: usize,
    #[serde(flatten)]
    details: D,
}

#[derive(Debug, Serialize)]
struct End {
    reason: &'static str,
    secs: u64,
    events: u64,
    queries: u64,
}

#[derive(Debug, Serialize)]
struct EventDetails {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pubkey: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<u16>,
    result: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
}

#[derive(Debug, Serialize)]
struct Auth {
    #[serde(skip_serializing_if = "Option::is_none")]
    pubkey: Option<String>,
    result: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
}

#[derive(Debug, Serialize)]
struct Query {
    verb: QueryVerb,
    sub: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    filters: Option<usize>,
}

#[derive(Debug, Serialize)]
struct Change {
    admin: String,
    method: &'static str,
    target: String,
    result: &'static str,
}

#[derive(Debug, Serialize)]
struct Lost {
    count: u64,
}

#[derive(Debug, Serialize)]
struct Omitted {
    src: String,
    count: u64,
    #[serde(serialize_with = "as_text")]
    from: UtcTime,
    #[serde(serialize_with = "as_text")]
    to: UtcTime,
}

#[derive(Debug, Serialize)]
struct FullFile {
    max_mib: u64,
}

#[derive(Debug, Deserialize)]
struct Note<'l> {
    e: &'l str,
    count: Option<u64>,
    max_mib: Option<u64>,
}

fn lines_lost_with(json: &[u8]) -> u64 {
    match serde_json::from_slice(json) {
        Ok(Note { e: FULL, .. }) => 0,
        Ok(Note {
            e: DROPPED | OMITTED,
            count: Some(count),
            ..
        }) => count,
        _ => 1,
    }
}

fn limit_noted_at_end(text: &[u8]) -> Option<u64> {
    let text = text.strip_suffix(b"\n").unwrap_or(text);
    let last_line = text.rsplit(|byte| *byte == b'\n').next()?;
    match serde_json::from_slice(last_line) {
        Ok(Note {
            e: FULL, max_mib, ..
        }) => max_mib,
        _ => None,
    }
}

fn as_text<S: Serializer>(value: &impl ToString, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&value.to_string())
}

fn as_text_if_known<S: Serializer>(
    value: &Option<impl ToString>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match value {
        Some(value) => as_text(value, serializer),
        None => serializer.serialize_none(),
    }
}

impl Line {
    fn new(
        unix_millis: u64,
        e: &'static str,
        src: Option<Source>,
        details: &impl Serialize,
    ) -> Option<Self> {
        let t = UtcTime::new(unix_millis);
        let record = Record { t, e, src, details };
        let mut json = Vec::with_capacity(USUAL_LINE_BYTES);
        let mut serializer = serde_json::Serializer::with_formatter(&mut json, OneLine);
        record.serialize(&mut serializer).ok()?;
        json.push(b'\n');
        Some(Self { day: t.day(), json })
    }

    fn of_lost_lines(unix_millis: u64, count: u64) -> Option<Self> {
        Self::new(unix_millis, DROPPED, None, &Lost { count })
    }

    fn of_omitted_lines(unix_millis: u64, source: SourceKey, omission: Omission) -> Option<Self> {
        let omitted = Omitted {
            src: text_of(source),
            count: omission.count,
            from: UtcTime::new(omission.first_unix_millis),
            to: UtcTime::new(omission.last_unix_millis),
        };
        Self::new(unix_millis, OMITTED, None, &omitted)
    }

    fn of_full_file(unix_millis: u64, max_mib: u64) -> Option<Self> {
        Self::new(unix_millis, FULL, None, &FullFile { max_mib })
    }
}

impl AccessLog {
    pub fn open(
        config: &config::AccessLog,
        clock: Clock,
    ) -> Result<(Self, Recorder), AccessLogError> {
        Self::with_queue_of(QUEUE_LINES, config, clock)
    }

    fn with_queue_of(
        lines: usize,
        config: &config::AccessLog,
        clock: Clock,
    ) -> Result<(Self, Recorder), AccessLogError> {
        let failed = |source| AccessLogError {
            path: config.dir.clone(),
            source,
        };
        let files = DayFiles::in_folder(&config.dir, config.keep_days).map_err(failed)?;
        let (lines, incoming) = sync_channel(lines);
        let lost = Arc::new(AtomicU64::new(0));
        let limit = SizeLimit::of_mib(config.max_file_size_mib);
        let limiter = LineLimiter::new(RateLimit {
            per_sec: config.line_rate_per_sec_per_ip,
            burst: config.line_burst_per_ip,
        });
        let recorder = Recorder::new(
            incoming,
            Arc::clone(&lost),
            limiter.clone(),
            clock.clone(),
            files,
            limit,
        )
        .map_err(failed)?;
        let log = Self {
            lines,
            lost,
            limiter,
            clock,
            records_queries: config.queries,
        };
        Ok((log, recorder))
    }

    pub fn answered(&self, visit: &Visit<'_>, status: u16) {
        if self.omits_line_of(visit.source) {
            return;
        }
        let details = Http {
            method: visit
                .request
                .map(|request| shortened(request.method.as_bytes())),
            status,
            visitor: visit.into(),
        };
        self.record("http", visit.source, &details);
    }

    pub fn answered_call(&self, source: Source, visitor: Visitor, status: u16) {
        if self.omits_line_of(source) {
            return;
        }
        let details = Http {
            method: Some("POST".to_owned()),
            status,
            visitor,
        };
        self.record("http", source, &details);
    }

    pub fn changed(&self, source: Source, change: &ChangeRecord) {
        let details = Change {
            admin: change.admin.to_string(),
            method: change.method,
            target: shortened(change.target.as_bytes()),
            result: match change.result {
                ChangeResult::Done => "done",
                ChangeResult::Refused => "refused",
                ChangeResult::NotSaved => "failed",
                ChangeResult::NotErased => "not_erased",
            },
        };
        self.record("change", source, &details);
    }

    pub fn opened(&self, client: Client, visitor: &Visitor) {
        self.record_of_connection("open", client, visitor);
    }

    pub fn closed(&self, client: Client, reason: &'static str, secs: u64, received: Received) {
        let Received { events, queries } = received;
        let end = End {
            reason,
            secs,
            events,
            queries,
        };
        self.record_of_connection("close", client, end);
    }

    pub fn event(&self, client: Client, event: &Event, result: EventResult) {
        if !result.is_always_recorded() && self.omits_line_of(client.source) {
            return;
        }
        let details = EventDetails {
            id: hex::encode(&event.id),
            pubkey: Some(hex::encode(&event.pubkey)),
            kind: Some(event.kind),
            result: result.name(),
            reason: result.reason(),
        };
        self.record_of_connection("event", client, details);
    }

    pub fn malformed_event(&self, client: Client, id: &Id) {
        if self.omits_line_of(client.source) {
            return;
        }
        let result = EventResult::MALFORMED;
        let details = EventDetails {
            id: hex::encode(id),
            pubkey: None,
            kind: None,
            result: result.name(),
            reason: result.reason(),
        };
        self.record_of_connection("event", client, details);
    }

    pub fn auth(&self, client: Client, pubkey: Option<&Pubkey>, result: Result<(), &'static str>) {
        if self.omits_line_of(client.source) {
            return;
        }
        let details = Auth {
            pubkey: pubkey.map(|pubkey| hex::encode(pubkey)),
            result: match result {
                Ok(()) => "accepted",
                Err(_) => "refused",
            },
            reason: result.err(),
        };
        self.record_of_connection("auth", client, details);
    }

    pub fn query(&self, client: Client, verb: QueryVerb, sub: &str, filters: Option<usize>) {
        if !self.records_queries || self.omits_line_of(client.source) {
            return;
        }
        let details = Query {
            verb,
            sub: shortened(sub.as_bytes()),
            filters,
        };
        self.record_of_connection("query", client, details);
    }

    fn omits_line_of(&self, source: Source) -> bool {
        let is_allowed = self
            .limiter
            .allows_line(source, Instant::now(), self.clock.unix_millis());
        if !is_allowed {
            metrics::count_omitted_access_log_line();
        }
        !is_allowed
    }

    fn record_of_connection(&self, e: &'static str, client: Client, details: impl Serialize) {
        let Client {
            worker,
            conn,
            source,
        } = client;
        let details = OfConnection {
            conn,
            worker,
            details,
        };
        self.record(e, source, &details);
    }

    fn record(&self, e: &'static str, source: Source, details: &impl Serialize) {
        let line = Line::new(self.clock.unix_millis(), e, Some(source), details);
        let is_queued = line.is_some_and(|line| self.lines.try_send(line).is_ok());
        if !is_queued {
            self.lost.fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;
    use std::path::Path;

    use proptest::prelude::*;
    use sabotenic_proto::EventLimits;
    use serde_json::{Value, json};

    use super::*;
    use crate::handshake::RequestSummary;
    use crate::test_support::{TemporaryDir, country, temporary_dir};

    const NOON: u64 = 1_798_027_200_000;
    const FILE_OF_NOON: &str = "access-2026-12-23.jsonl";

    fn config_for(dir: &Path) -> config::AccessLog {
        config::AccessLog {
            enabled: true,
            dir: dir.to_owned(),
            keep_days: 0,
            max_file_size_mib: 1,
            queries: true,
            line_rate_per_sec_per_ip: 1,
            line_burst_per_ip: 20,
        }
    }

    fn open_at_noon(queue: usize) -> (AccessLog, Recorder, TemporaryDir) {
        let dir = temporary_dir();
        let clock = Clock::showing(Arc::new(AtomicU64::new(NOON)));
        let config = config_for(dir.path());
        let (log, recorder) = AccessLog::with_queue_of(queue, &config, clock).unwrap();
        (log, recorder, dir)
    }

    fn recorded(record: impl FnOnce(&AccessLog)) -> Vec<Value> {
        let (log, recorder, dir) = open_at_noon(100);
        record(&log);
        drop(log);
        recorder.run();
        let text = std::fs::read_to_string(dir.path().join(FILE_OF_NOON)).unwrap();
        assert!(text.is_empty() || text.ends_with('\n'));
        text.split_terminator('\n')
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn client() -> Client {
        Client {
            worker: 1,
            conn: 7,
            source: source(),
        }
    }

    fn source() -> Source {
        IpAddr::from([192, 0, 2, 1]).into()
    }

    fn event() -> Event {
        let json = json!({
            "id": "ab".repeat(32),
            "pubkey": "cd".repeat(32),
            "created_at": 1,
            "kind": 1,
            "tags": [["t", "secret tag"]],
            "content": "secret content",
            "sig": "ef".repeat(64),
        });
        Event::from_json_str(&json.to_string(), &EventLimits::default()).unwrap()
    }

    #[test]
    fn 行種別ごとに所定の項目のみを記録する() {
        let visit = Visit {
            source: source(),
            country: Some(country("JP")),
            request: Some(RequestSummary {
                method: "GET",
                path: "/",
                user_agent: Some(b"test"),
                origin: Some(b"https://client.example"),
            }),
        };
        let without_headers = Visit {
            country: None,
            request: visit.request.map(|request| RequestSummary {
                user_agent: None,
                origin: None,
                ..request
            }),
            ..visit
        };
        let received = Received {
            events: 3,
            queries: 2,
        };
        let refused = EventResult::Refused(RefusalReason::ContentTooLong);
        let change = ChangeRecord {
            admin: [0xef; 32].into(),
            method: "changerelayname",
            target: format!("\n{}", "x".repeat(1000)),
            result: ChangeResult::NotSaved,
        };
        let lines = recorded(|log| {
            log.answered(&visit, 200);
            log.answered(&without_headers, 404);
            log.answered(&Visit::without_request(source()), 503);
            log.opened(client(), &(&visit).into());
            log.event(client(), &event(), EventResult::Stored);
            log.event(client(), &event(), refused);
            log.malformed_event(client(), &event().id);
            log.auth(client(), Some(&event().pubkey), Ok(()));
            log.auth(client(), Some(&event().pubkey), Err("wrong_challenge"));
            log.auth(client(), None, Err("malformed"));
            log.query(client(), QueryVerb::Req, "sub", Some(2));
            log.query(client(), QueryVerb::Close, "sub", None);
            log.closed(client(), "closed", 12, received);
            log.answered_call(source(), (&visit).into(), 401);
            log.changed(source(), &change);
        });

        let target = lines.last().unwrap()["target"].as_str().unwrap();
        assert!((200..=256).contains(&target.len()), "{target}");
        let (t, src) = ("2026-12-23T12:00:00.000Z", "192.0.2.1");
        let (id, pubkey) = ("ab".repeat(32), "cd".repeat(32));
        let (ua, origin) = ("test", "https://client.example");
        let expected = [
            json!({"t": t, "e": "http", "src": src, "method": "GET", "status": 200,
                "path": "/", "ua": ua, "origin": origin, "country": "JP"}),
            json!({"t": t, "e": "http", "src": src, "method": "GET", "status": 404, "path": "/"}),
            json!({"t": t, "e": "http", "src": src, "status": 503}),
            json!({"t": t, "e": "open", "src": src, "conn": 7, "worker": 1,
                "path": "/", "ua": ua, "origin": origin, "country": "JP"}),
            json!({"t": t, "e": "event", "src": src, "conn": 7, "worker": 1,
                "id": id, "pubkey": pubkey, "kind": 1, "result": "stored"}),
            json!({"t": t, "e": "event", "src": src, "conn": 7, "worker": 1,
                "id": id, "pubkey": pubkey, "kind": 1, "result": "refused",
                "reason": "content_too_long"}),
            json!({"t": t, "e": "event", "src": src, "conn": 7, "worker": 1,
                "id": id, "result": "refused", "reason": "malformed"}),
            json!({"t": t, "e": "auth", "src": src, "conn": 7, "worker": 1,
                "pubkey": pubkey, "result": "accepted"}),
            json!({"t": t, "e": "auth", "src": src, "conn": 7, "worker": 1,
                "pubkey": pubkey, "result": "refused", "reason": "wrong_challenge"}),
            json!({"t": t, "e": "auth", "src": src, "conn": 7, "worker": 1,
                "result": "refused", "reason": "malformed"}),
            json!({"t": t, "e": "query", "src": src, "conn": 7, "worker": 1,
                "verb": "REQ", "sub": "sub", "filters": 2}),
            json!({"t": t, "e": "query", "src": src, "conn": 7, "worker": 1,
                "verb": "CLOSE", "sub": "sub"}),
            json!({"t": t, "e": "close", "src": src, "conn": 7, "worker": 1,
                "reason": "closed", "secs": 12, "events": 3, "queries": 2}),
            json!({"t": t, "e": "http", "src": src, "method": "POST", "status": 401,
                "path": "/", "ua": ua, "origin": origin, "country": "JP"}),
            json!({"t": t, "e": "change", "src": src, "admin": "ef".repeat(32),
                "method": "changerelayname", "target": target, "result": "failed"}),
        ];
        assert_eq!(lines, expected);
    }

    #[test]
    fn 書き込み結果は保存済み_重複_拒否を区別する() {
        let decided = |outcome| EventResult::from(WriteResult::Decided(outcome));
        for (result, name, reason) in [
            (decided(WriteOutcome::Stored), "stored", None),
            (decided(WriteOutcome::Replaced), "replaced", None),
            (decided(WriteOutcome::Duplicate), "duplicate", None),
            (decided(WriteOutcome::Ephemeral), "broadcast", None),
            (
                decided(WriteOutcome::Superseded),
                "refused",
                Some("superseded"),
            ),
            (decided(WriteOutcome::Deleted), "refused", Some("deleted")),
            (decided(WriteOutcome::Vanished), "refused", Some("vanished")),
            (
                decided(WriteOutcome::VanishLimitReached),
                "refused",
                Some("vanish_limit"),
            ),
            (decided(WriteOutcome::Expired), "refused", Some("expired")),
            (decided(WriteOutcome::Full), "refused", Some("storage_full")),
            (WriteResult::Failed.into(), "failed", None),
            (
                VerifyError::IdMismatch.into(),
                "refused",
                Some("id_mismatch"),
            ),
        ] {
            assert_eq!((result.name(), result.reason()), (name, reason));
        }
    }

    #[test]
    fn クエリは記録設定が有効な場合のみ記録する() {
        let (mut log, recorder, _dir) = open_at_noon(1);
        log.records_queries = false;
        log.query(client(), QueryVerb::Req, "sub", Some(1));
        drop(log);
        assert_eq!(recorder.queued_lines(), 0);
    }

    #[test]
    fn キューが満杯なら破棄し_破棄件数を後で記録する() {
        let (log, recorder, dir) = open_at_noon(3);
        for _ in 0..10 {
            log.event(client(), &event(), EventResult::Stored);
        }
        assert_eq!(log.lost.load(Ordering::Relaxed), 7);
        drop(log);
        recorder.run();
        let text = std::fs::read_to_string(dir.path().join(FILE_OF_NOON)).unwrap();
        let lines: Vec<Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), 4);
        assert_eq!(
            lines[3],
            json!({"t": "2026-12-23T12:00:00.000Z", "e": "dropped", "count": 7})
        );
    }

    #[test]
    fn 接続元ごとの行数の上限を超えた行は省略し_件数と期間を_1_行にまとめて記録する() {
        let other = Client {
            source: IpAddr::from([192, 0, 2, 2]).into(),
            ..client()
        };
        let lines = recorded(|log| {
            for _ in 0..15 {
                log.query(client(), QueryVerb::Req, "sub", Some(1));
                log.malformed_event(client(), &event().id);
            }
            log.answered(&Visit::without_request(source()), 503);
            for result in [EventResult::RATE_LIMITED, EventResult::Duplicate] {
                log.event(client(), &event(), result);
            }
            log.answered_call(source(), (&Visit::without_request(source())).into(), 401);
            for result in [Ok(()), Err("malformed")] {
                log.auth(client(), None, result);
            }
            log.query(other, QueryVerb::Close, "sub", None);
        });
        let (kept, of_other) = lines[..21].split_at(20);
        assert!(kept.iter().all(|line| line["src"] == "192.0.2.1"));
        assert_eq!(of_other[0]["src"], "192.0.2.2");
        let t = "2026-12-23T12:00:00.000Z";
        let omitted = json!({
            "t": t, "e": "omitted", "src": "192.0.2.1", "count": 16, "from": t, "to": t,
        });
        assert_eq!(lines[21..], [omitted]);
    }

    #[test]
    fn 接続の開始と終了_保存したイベント_管理者の変更は_行数の上限に達しても省略しない() {
        let change = ChangeRecord {
            admin: [0xef; 32].into(),
            method: "banpubkey",
            target: "ab".repeat(32),
            result: ChangeResult::Done,
        };
        let visitor = Visitor::from(&Visit::without_request(source()));
        let lines = recorded(|log| {
            for _ in 0..30 {
                log.query(client(), QueryVerb::Req, "sub", Some(1));
            }
            for _ in 0..5 {
                log.opened(client(), &visitor);
                log.event(client(), &event(), EventResult::Stored);
                log.event(client(), &event(), EventResult::Replaced);
                log.changed(source(), &change);
                log.closed(client(), "closed", 1, Received::default());
            }
        });
        let count = |kind: &str| lines.iter().filter(|line| line["e"] == kind).count();
        assert_eq!(
            ["query", "open", "event", "change", "close", "omitted"].map(count),
            [20, 5, 10, 5, 5, 1]
        );
        assert_eq!(lines.last().unwrap()["count"], 10);
    }

    #[test]
    fn 設定したサイズ上限を書き込みに適用する() {
        let dir = temporary_dir();
        let path = dir.path().join(FILE_OF_NOON);
        let almost_full = format!("{}\n", "x".repeat(1024 * 1024 - 100));
        std::fs::write(&path, &almost_full).unwrap();
        let clock = Clock::showing(Arc::new(AtomicU64::new(NOON)));
        let (log, recorder) = AccessLog::open(&config_for(dir.path()), clock).unwrap();
        log.event(client(), &event(), EventResult::Stored);
        drop(log);
        recorder.run();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            text.strip_prefix(&almost_full).unwrap(),
            "{\"t\":\"2026-12-23T12:00:00.000Z\",\"e\":\"full\",\"max_mib\":1}\n"
        );
    }

    #[test]
    fn マーカー行は最終行にあるときだけ読み取る() {
        let mark = Line::of_full_file(NOON, 1024).unwrap().json;
        let mark = String::from_utf8(mark).unwrap();
        let without_newline = mark.trim_end();
        let dropped = String::from_utf8(Line::of_lost_lines(NOON, 7).unwrap().json).unwrap();
        for (text, expected) in [
            (mark.clone(), Some(1024)),
            (format!("{dropped}{mark}"), Some(1024)),
            (format!("cut short\n{without_newline}"), Some(1024)),
            (format!("{mark}{dropped}"), None),
            (format!("{mark}\n"), None),
            (format!("x{mark}"), None),
            (
                without_newline[..without_newline.len() - 1].to_owned(),
                None,
            ),
            (String::new(), None),
        ] {
            assert_eq!(limit_noted_at_end(text.as_bytes()), expected, "{text:?}");
        }
    }

    #[test]
    fn 書き込めなかった行を数えるとき_破棄件数と省略件数の行は中の件数を_マーカー行は_0_と数える() {
        let json = |line: Option<Line>| line.unwrap().json;
        assert_eq!(lines_lost_with(&json(Line::of_lost_lines(NOON, 7))), 7);
        assert_eq!(lines_lost_with(&json(Line::of_full_file(NOON, 1))), 0);
        let omission = Omission {
            count: 9,
            first_unix_millis: NOON,
            last_unix_millis: NOON,
        };
        let omitted = Line::of_omitted_lines(NOON, source().into(), omission);
        assert_eq!(lines_lost_with(&json(omitted)), 9);
        let query = Query {
            verb: QueryVerb::Req,
            sub: "{\"e\":\"full\"}".to_owned(),
            filters: Some(3),
        };
        let query = Line::new(NOON, "query", Some(source()), &query);
        assert_eq!(lines_lost_with(&json(query)), 1);
        assert_eq!(lines_lost_with(b"cut short"), 1);
    }

    #[test]
    fn ディレクトリを作成できなければ開けない() {
        let dir = temporary_dir();
        let occupied = dir.path().join("occupied");
        std::fs::write(&occupied, "").unwrap();
        let error = AccessLog::open(&config_for(&occupied), Clock::of_system()).unwrap_err();
        assert!(error.to_string().contains("occupied"), "{error}");
    }

    proptest! {
        #[test]
        fn 任意のバイト列でも_1_行の有効な_json_になり項目数がそろう(
            ua in prop::collection::vec(any::<u8>(), 0..600),
            origin in prop::collection::vec(any::<u8>(), 0..600),
            path in any::<String>(),
            sub in any::<String>(),
        ) {
            let visit = Visit {
                source: source(),
                country: None,
                request: Some(RequestSummary {
                    method: "GET",
                    path: &path,
                    user_agent: Some(&ua),
                    origin: Some(&origin),
                }),
            };
            let open = OfConnection { conn: 7, worker: 1, details: Visitor::from(&visit) };
            let query = OfConnection {
                conn: 7,
                worker: 1,
                details: Query {
                    verb: QueryVerb::Count,
                    sub: shortened(sub.as_bytes()),
                    filters: Some(1),
                },
            };
            let open = Line::new(NOON, "open", Some(source()), &open).unwrap().json;
            let query = Line::new(NOON, "query", Some(source()), &query).unwrap().json;
            for line in [&open, &query] {
                let text = std::str::from_utf8(line).unwrap();
                let body = text.strip_suffix('\n').unwrap();
                prop_assert!(!body.contains(char::is_control));
                prop_assert_eq!(body.lines().count(), 1);
            }
            let open: Value = serde_json::from_slice(&open).unwrap();
            let query: Value = serde_json::from_slice(&query).unwrap();
            for (value, given) in [
                (&open["ua"], ua.as_slice()),
                (&open["origin"], &origin),
                (&open["path"], path.as_bytes()),
                (&query["sub"], sub.as_bytes()),
            ] {
                let read = value.as_str().unwrap();
                prop_assert!(read.len() <= text::MAX_BYTES);
                prop_assert!(String::from_utf8_lossy(given).starts_with(read));
            }
            let names = |value: &Value| value.as_object().unwrap().len();
            prop_assert_eq!((names(&open), names(&query)), (8, 8));
        }
    }
}
