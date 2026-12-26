mod awaited_receipts;
mod counter;
mod exporter;
mod histogram;
mod labels;
mod readings;
mod summary;
mod text;

use std::cell::OnceCell;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use sabotenic_proto::{ClientMessage, ErrorReply, MessageErrorKind};

pub use self::awaited_receipts::AwaitedReceipts;
use self::counter::{ThreadCounts, Totals};
pub use self::exporter::Exporter;
#[cfg(target_os = "linux")]
pub use self::exporter::OPEN_FILES as OPEN_FILES_OF_EXPORTER;
use self::histogram::whole_nanos;
#[cfg(unix)]
pub use self::labels::ProfileNotice;
pub use self::labels::{
    AuthenticationFailure, ClosedReason, ConnectionEnd, ConnectionRefusal, ManagementResult,
    RefusalReason, SyncRefusalReason, WriteQueueShare,
};
use self::labels::{EventOutcome, HttpStatus, MessageType};
pub use self::readings::Readings;
use crate::access_log::EventResult;

thread_local! {
    static COUNTS_OF_THIS_THREAD: OnceCell<Arc<ThreadCounts>> = const { OnceCell::new() };
}

fn here(count: impl FnOnce(&ThreadCounts)) {
    let _ = COUNTS_OF_THIS_THREAD.try_with(|counts| {
        if let Some(counts) = counts.get() {
            count(counts);
        }
    });
}

#[derive(Debug, Clone, Default)]
pub struct Metrics {
    threads: Arc<Mutex<Vec<Arc<ThreadCounts>>>>,
}

#[derive(Debug)]
pub struct Recorder(Arc<ThreadCounts>);

impl Metrics {
    pub fn recorder(&self) -> Recorder {
        let counts = Arc::new(ThreadCounts::default());
        self.threads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Arc::clone(&counts));
        Recorder(counts)
    }

    pub fn totals(&self) -> Totals {
        Totals::of(&*self.threads.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl Recorder {
    pub fn count_on_this_thread(self) {
        let Self(counts) = self;
        COUNTS_OF_THIS_THREAD.with(|place| {
            let _ = place.set(counts);
        });
    }
}

#[derive(Debug)]
pub struct OpenConnection {
    end: ConnectionEnd,
}

impl OpenConnection {
    pub fn begin() -> Self {
        here(|counts| counts.connections_opened.add(0, 1));
        Self {
            end: ConnectionEnd::Aborted,
        }
    }

    pub fn end(mut self, end: ConnectionEnd) {
        self.end = end;
    }
}

impl Drop for OpenConnection {
    fn drop(&mut self) {
        here(|counts| counts.connections_closed.add(self.end as usize, 1));
    }
}

#[derive(Debug)]
pub struct OngoingRegistration(());

impl OngoingRegistration {
    pub fn begin() -> Self {
        here(|counts| counts.registrations_begun.add(0, 1));
        Self(())
    }
}

impl Drop for OngoingRegistration {
    fn drop(&mut self) {
        here(|counts| counts.registrations_ended.add(0, 1));
    }
}

#[derive(Debug)]
pub struct OngoingSync(());

impl OngoingSync {
    pub fn begin() -> Self {
        here(|counts| counts.syncs_opened.add(0, 1));
        Self(())
    }
}

impl Drop for OngoingSync {
    fn drop(&mut self) {
        here(|counts| counts.syncs_ended.add(0, 1));
    }
}

pub fn count_accepted_connection() {
    here(|counts| counts.connections_accepted.add(0, 1));
}

pub fn count_refused_connection(reason: ConnectionRefusal) {
    here(|counts| counts.connections_refused.add(reason as usize, 1));
}

pub fn count_http_response(status: Option<u16>) {
    let status = status.map_or(HttpStatus::Other, HttpStatus::from);
    here(|counts| counts.http_responses.add(status as usize, 1));
}

pub fn count_message<E>(message: &Result<ClientMessage, E>) {
    if let Ok(message) = message {
        count_message_of(message.into());
    }
}

pub fn count_unreadable_message(
    text: &str,
    reply: &ErrorReply,
    refused_for: Result<MessageErrorKind, OverRate>,
) {
    let message = MessageType::of_unreadable(ClientMessage::label_of(text));
    count_message_of(message);
    if message == MessageType::Event {
        count_event(EventResult::MALFORMED);
    }
    match reply {
        ErrorReply::Closed { .. } => count_closed_request(
            refused_for.map_or_else(|OverRate| ClosedReason::RateLimited, ClosedReason::from),
        ),
        ErrorReply::NegErr { .. } => count_refused_sync(refused_for.map_or_else(
            |OverRate| SyncRefusalReason::RateLimited,
            SyncRefusalReason::from,
        )),
        ErrorReply::Notice | ErrorReply::Ok(_) => {}
    }
}

#[derive(Debug, Clone, Copy)]
pub struct OverRate;

pub fn count_binary_message() {
    count_message_of(MessageType::Binary);
}

fn count_message_of(message: MessageType) {
    here(|counts| counts.messages.add(message as usize, 1));
}

pub fn count_event(result: EventResult) {
    here(|counts| {
        counts.events.add(EventOutcome::from(result) as usize, 1);
        if let EventResult::Refused(reason) = result {
            counts.refused_events.add(reason as usize, 1);
        }
    });
}

pub fn count_authentication(result: Result<(), AuthenticationFailure>) {
    here(|counts| match result {
        Ok(()) => counts.authentications.add(0, 1),
        Err(failure) => counts.failed_authentications.add(failure as usize, 1),
    });
}

pub fn count_deliveries(subscriptions: usize) {
    here(|counts| counts.deliveries.add(0, subscriptions as u64));
}

pub fn count_sent_bytes(bytes: usize) {
    here(|counts| counts.sent_bytes.add(0, bytes as u64));
}

pub fn count_opened_subscription() {
    here(|counts| counts.subscriptions_opened.add(0, 1));
}

pub fn count_ended_subscription() {
    here(|counts| counts.subscriptions_ended.add(0, 1));
}

pub fn count_closed_request(reason: ClosedReason) {
    here(|counts| counts.closed_requests.add(reason as usize, 1));
}

pub fn count_finished_sync() {
    here(|counts| counts.syncs_finished.add(0, 1));
}

pub fn count_refused_sync(reason: SyncRefusalReason) {
    here(|counts| counts.refused_syncs.add(reason as usize, 1));
}

pub fn count_management_call(result: ManagementResult) {
    here(|counts| counts.management_calls.add(result as usize, 1));
}

#[cfg(unix)]
pub fn count_profile_notice(result: ProfileNotice) {
    here(|counts| counts.profile_notices.add(result as usize, 1));
}

pub fn count_omitted_access_log_line() {
    here(|counts| counts.omitted_access_log_lines.add(0, 1));
}

pub fn note_subscription_index_bytes(bytes: usize) {
    here(|counts| counts.subscription_index_bytes.set(0, bytes as u64));
}

pub fn observe_stored_events_sent(since_req: Duration) {
    here(|counts| counts.req_to_eose.observe(since_req));
}

pub fn count_requested_write() {
    here(|counts| counts.writes_requested.add(0, 1));
}

pub fn count_write_queue_wait(full: WriteQueueShare) {
    here(|counts| counts.write_queue_waits.add(full as usize, 1));
}

pub fn observe_commit(elapsed: Duration, events: usize) {
    here(|counts| {
        counts.commit.observe(elapsed);
        counts.writes_decided.add(0, events as u64);
    });
}

pub fn count_query_time(elapsed: Duration) {
    here(|counts| counts.query_nanos.add(0, whole_nanos(elapsed)));
}

#[cfg(test)]
mod tests {
    use sabotenic_proto::MessageLimits;

    use super::*;

    fn totals_after(run: impl FnOnce() + Send) -> Totals {
        let metrics = Metrics::default();
        let recorder = metrics.recorder();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                recorder.count_on_this_thread();
                run();
            });
        });
        metrics.totals()
    }

    #[test]
    fn 数える先を決めていないスレッドの分は_どこにも数えない() {
        let metrics = Metrics::default();
        let _unused = metrics.recorder();
        std::thread::scope(|scope| {
            scope.spawn(count_accepted_connection);
        });
        assert_eq!(metrics.totals(), Totals::default());
    }

    #[test]
    fn 複数のスレッドで数えても_取りこぼさずに合計する() {
        const THREADS: u64 = 4;
        const EACH: u64 = 100_000;
        let metrics = Metrics::default();
        std::thread::scope(|scope| {
            for _ in 0..THREADS {
                let recorder = metrics.recorder();
                scope.spawn(|| {
                    recorder.count_on_this_thread();
                    for _ in 0..EACH {
                        count_deliveries(3);
                    }
                });
            }
        });
        assert_eq!(metrics.totals().deliveries, [THREADS * EACH * 3]);
    }

    #[test]
    fn 閉じた理由を渡さずに捨てた接続は_打ち切りとして数える() {
        let totals = totals_after(|| {
            OpenConnection::begin().end(ConnectionEnd::PeerLeft);
            drop(OpenConnection::begin());
            std::mem::forget(OpenConnection::begin());
        });
        assert_eq!(totals.connections_opened, [3]);
        assert_eq!(totals.open_connections(), 1);
        let ended = |end: ConnectionEnd| totals.connections_closed[end as usize];
        assert_eq!(ended(ConnectionEnd::PeerLeft), 1);
        assert_eq!(ended(ConnectionEnd::Aborted), 1);
    }

    #[test]
    fn 分割登録は_途中で取り消しても_進行中の数に残らない() {
        let totals = totals_after(|| {
            drop(OngoingRegistration::begin());
            std::mem::forget(OngoingRegistration::begin());
        });
        assert_eq!(totals.registrations_begun, [2]);
        assert_eq!(totals.ongoing_registrations(), 1);
    }

    #[test]
    fn 同期は_どの経路で捨てても_今の数から引く() {
        let totals = totals_after(|| {
            drop(OngoingSync::begin());
            std::mem::forget(OngoingSync::begin());
        });
        assert_eq!(totals.syncs_opened, [2]);
        assert_eq!(totals.open_syncs(), 1);
    }

    #[test]
    fn 読めないメッセージは_種別と_返した応答の両方で数える() {
        let limits = MessageLimits::default();
        let totals = totals_after(|| {
            for text in [
                r#"["EVENT",{}]"#,
                r#"["REQ","s",{"kinds":"x"}]"#,
                r#"["REQ","s",{"search":"x"}]"#,
                r#"["REQ"]"#,
                r#"["OTHER"]"#,
                "x",
            ] {
                let error = ClientMessage::parse_str(text, &limits).unwrap_err();
                count_unreadable_message(text, &error.reply, Ok(error.kind));
            }
            for (text, refused_for) in [
                (r#"["NEG-OPEN","s",{"kinds":"x"},"61"]"#, None),
                (r#"["NEG-OPEN","s",{"search":"x"},"61"]"#, None),
                (r#"["NEG-MSG","s","zz"]"#, Some(OverRate)),
            ] {
                let error = ClientMessage::parse_str(text, &limits).unwrap_err();
                let refused_for = refused_for.map_or(Ok(error.kind), Err);
                count_unreadable_message(text, &error.reply, refused_for);
            }
        });
        let messages = |of: MessageType| totals.messages[of as usize];
        assert_eq!(messages(MessageType::Event), 1);
        assert_eq!(messages(MessageType::Req), 3);
        assert_eq!(messages(MessageType::Unknown), 2);
        let malformed = totals.refused_events[RefusalReason::Malformed as usize];
        assert_eq!((malformed, totals.events.iter().sum()), (1, 1));
        let closed = |reason: ClosedReason| totals.closed_requests[reason as usize];
        assert_eq!(closed(ClosedReason::Malformed), 1);
        assert_eq!(closed(ClosedReason::Unsupported), 1);
        assert_eq!(totals.closed_requests.iter().sum::<u64>(), 2);
        assert_eq!(messages(MessageType::NegOpen), 2);
        assert_eq!(messages(MessageType::NegMsg), 1);
        let refused = |reason: SyncRefusalReason| totals.refused_syncs[reason as usize];
        assert_eq!(refused(SyncRefusalReason::Malformed), 1);
        assert_eq!(refused(SyncRefusalReason::Unsupported), 1);
        assert_eq!(refused(SyncRefusalReason::RateLimited), 1);
        assert_eq!(totals.refused_syncs.iter().sum::<u64>(), 3);
    }
}
