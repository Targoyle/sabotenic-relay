use std::fmt::{Display, Write};

use super::histogram::{HistogramTotal, seconds};
use super::labels::{
    AuthenticationFailure, ClosedReason, ConnectionEnd, ConnectionRefusal, EventOutcome,
    HttpStatus, Label, ManagementResult, MessageType, ProfileNotice, RefusalReason,
    SyncRefusalReason, WriteQueueShare,
};
use super::readings::Snapshot;

pub const CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";
const PREFIX: &str = "sabotenic_";
const USUAL_BYTES: usize = 24 * 1024;

struct Page(String);

pub fn prometheus_text(snapshot: &Snapshot) -> String {
    let mut page = Page(String::with_capacity(USUAL_BYTES));
    page.connections(snapshot);
    page.messages(snapshot);
    page.syncs(snapshot);
    page.management(snapshot);
    page.profiles(snapshot);
    page.access_log(snapshot);
    page.latencies(snapshot);
    page.queues_and_memory(snapshot);
    page.database(snapshot);
    page.0
}

impl Page {
    fn line(&mut self, line: std::fmt::Arguments<'_>) {
        let Self(text) = self;
        let _ = writeln!(text, "{PREFIX}{line}");
    }

    fn describe(&mut self, name: &str, kind: &str, help: &str) {
        let Self(text) = self;
        let _ = writeln!(text, "# HELP {PREFIX}{name} {help}");
        let _ = writeln!(text, "# TYPE {PREFIX}{name} {kind}");
    }

    fn gauge(&mut self, name: &str, help: &str, value: impl Display) {
        self.describe(name, "gauge", help);
        self.line(format_args!("{name} {value}"));
    }

    fn counter(&mut self, name: &str, help: &str, value: impl Display) {
        self.describe(name, "counter", help);
        self.line(format_args!("{name} {value}"));
    }

    fn counters<L: Label>(&mut self, name: &str, help: &str, key: &str, counts: &[u64]) {
        self.describe(name, "counter", help);
        for (label, count) in L::ALL.iter().zip(counts) {
            let label = label.text();
            self.line(format_args!("{name}{{{key}=\"{label}\"}} {count}"));
        }
    }

    fn histogram(&mut self, name: &str, help: &str, total: &HistogramTotal) {
        self.describe(name, "histogram", help);
        for (bound, count) in total.cumulative() {
            match bound {
                Some(bound) => self.line(format_args!("{name}_bucket{{le=\"{bound}\"}} {count}")),
                None => self.line(format_args!("{name}_bucket{{le=\"+Inf\"}} {count}")),
            }
        }
        self.line(format_args!("{name}_sum {}", total.sum_seconds()));
        self.line(format_args!("{name}_count {}", total.count()));
    }

    fn connections(&mut self, snapshot: &Snapshot) {
        let totals = &snapshot.totals;
        let [accepted] = totals.connections_accepted;
        self.counter(
            "connections_accepted_total",
            "Connections accepted by the listeners, before the HTTP request is read.",
            accepted,
        );
        self.counters::<ConnectionRefusal>(
            "connections_refused_total",
            "Connections that ended before a WebSocket was opened, by reason.",
            "reason",
            &totals.connections_refused,
        );
        self.counters::<HttpStatus>(
            "http_responses_total",
            "HTTP responses to the first request of a connection, by status code.",
            "status",
            &totals.http_responses,
        );
        self.gauge(
            "connections_open",
            "WebSocket connections open now.",
            totals.open_connections(),
        );
        let [opened] = totals.connections_opened;
        self.counter(
            "connections_opened_total",
            "WebSocket connections opened.",
            opened,
        );
        self.counters::<ConnectionEnd>(
            "connections_closed_total",
            "WebSocket connections closed, by reason.",
            "reason",
            &totals.connections_closed,
        );
    }

    fn messages(&mut self, snapshot: &Snapshot) {
        let totals = &snapshot.totals;
        self.counters::<MessageType>(
            "messages_received_total",
            "WebSocket messages received from clients, by type.",
            "type",
            &totals.messages,
        );
        self.counters::<EventOutcome>(
            "events_total",
            "EVENT messages answered, by result.",
            "result",
            &totals.events,
        );
        self.counters::<RefusalReason>(
            "events_refused_total",
            "EVENT messages refused, by reason.",
            "reason",
            &totals.refused_events,
        );
        let [authentications] = totals.authentications;
        self.counter(
            "authentications_total",
            "AUTH messages accepted.",
            authentications,
        );
        self.counters::<AuthenticationFailure>(
            "authentications_failed_total",
            "AUTH messages refused, by reason.",
            "reason",
            &totals.failed_authentications,
        );
        let [deliveries] = totals.deliveries;
        self.counter(
            "event_deliveries_total",
            "Matches of a new event with a subscription.",
            deliveries,
        );
        let [sent_bytes] = totals.sent_bytes;
        self.counter(
            "sent_bytes_total",
            "Bytes written to WebSocket connections.",
            sent_bytes,
        );
        self.gauge(
            "subscriptions_open",
            "Subscriptions open now.",
            totals.open_subscriptions(),
        );
        self.gauge(
            "subscriptions_registering",
            "Subscriptions with many filter values that are being registered in several steps.",
            totals.ongoing_registrations(),
        );
        let [opened] = totals.subscriptions_opened;
        self.counter(
            "subscriptions_opened_total",
            "Subscriptions opened by REQ.",
            opened,
        );
        self.counters::<ClosedReason>(
            "requests_closed_total",
            "REQ and COUNT requests ended with CLOSED, by reason.",
            "reason",
            &totals.closed_requests,
        );
    }

    fn syncs(&mut self, snapshot: &Snapshot) {
        let totals = &snapshot.totals;
        self.gauge(
            "syncs_open",
            "Syncs (NIP-77) open now.",
            totals.open_syncs(),
        );
        let [opened] = totals.syncs_opened;
        self.counter("syncs_opened_total", "Syncs opened by NEG-OPEN.", opened);
        let [finished] = totals.syncs_finished;
        self.counter(
            "syncs_finished_total",
            "Open syncs ended by the client with NEG-CLOSE.",
            finished,
        );
        self.counters::<SyncRefusalReason>(
            "syncs_refused_total",
            "NEG-ERR messages sent, by reason.",
            "reason",
            &totals.refused_syncs,
        );
    }

    fn management(&mut self, snapshot: &Snapshot) {
        self.counters::<ManagementResult>(
            "management_calls_total",
            "Calls of the management API, by result.",
            "result",
            &snapshot.totals.management_calls,
        );
    }

    fn profiles(&mut self, snapshot: &Snapshot) {
        self.counters::<ProfileNotice>(
            "profile_notices_total",
            "Notices of wanted profiles to the profile fetcher, by result.",
            "result",
            &snapshot.totals.profile_notices,
        );
    }

    fn access_log(&mut self, snapshot: &Snapshot) {
        let [omitted] = snapshot.totals.omitted_access_log_lines;
        self.counter(
            "access_log_omitted_lines_total",
            "Access log lines omitted because their source wrote too many lines.",
            omitted,
        );
    }

    fn latencies(&mut self, snapshot: &Snapshot) {
        let totals = &snapshot.totals;
        self.histogram(
            "event_ok_seconds",
            "Time from receiving an EVENT that needs a write to queueing its OK.",
            &totals.event_to_ok,
        );
        self.histogram(
            "req_eose_seconds",
            "Time from receiving a REQ to queueing its EOSE.",
            &totals.req_to_eose,
        );
        self.histogram(
            "commit_seconds",
            "Time the writer takes to write and commit one batch of events.",
            &totals.commit,
        );
        let [decided] = totals.writes_decided;
        self.counter(
            "commit_events_total",
            "Events whose result was decided by the writer.",
            decided,
        );
        let [query_nanos] = totals.query_nanos;
        self.counter(
            "query_busy_seconds_total",
            "Time the query threads spent on running queries.",
            seconds(query_nanos),
        );
    }

    fn queues_and_memory(&mut self, snapshot: &Snapshot) {
        self.gauge(
            "write_queue_events",
            "Events waiting for the writer, including the batch being written.",
            snapshot.totals.writes_in_queue(),
        );
        self.counters::<WriteQueueShare>(
            "write_queue_waits_total",
            "EVENT messages that waited for room in the write queue, by the share that was full.",
            "share",
            &snapshot.totals.write_queue_waits,
        );
        self.gauge(
            "query_queue_jobs",
            "Query slices waiting for a query thread.",
            snapshot.queries_waiting,
        );
        self.describe(
            "memory_bytes",
            "gauge",
            "Memory counted against each limit, by use.",
        );
        for memory in &snapshot.memory {
            let (of, used) = (memory.of.name(), memory.used);
            self.line(format_args!("memory_bytes{{use=\"{of}\"}} {used}"));
        }
        self.describe(
            "memory_limit_bytes",
            "gauge",
            "Configured limit of the counted memory, by use.",
        );
        for memory in &snapshot.memory {
            let (of, limit) = (memory.of.name(), memory.limit);
            self.line(format_args!("memory_limit_bytes{{use=\"{of}\"}} {limit}"));
        }
        let [index_bytes] = snapshot.totals.subscription_index_bytes;
        self.gauge(
            "subscription_index_bytes",
            "Part of the memory for subscriptions and queries that the subscription indexes use.",
            index_bytes,
        );
    }

    fn database(&mut self, snapshot: &Snapshot) {
        let Some(database) = &snapshot.database else {
            return;
        };
        self.gauge("database_events", "Events stored.", database.events);
        self.gauge(
            "database_used_bytes",
            "Size of the database pages in use.",
            database.used_bytes,
        );
        self.gauge(
            "database_save_limit_bytes",
            "Size of the pages in use above which new events are refused.",
            database.save_limit_bytes,
        );
        self.gauge(
            "database_map_bytes",
            "Configured size of the database map.",
            database.map_size,
        );
    }
}
