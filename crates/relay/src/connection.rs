use std::future::poll_fn;
use std::io::{self, IoSlice};
use std::pin::{Pin, pin};
use std::rc::Rc;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::BufMut;
use sabotenic_ws::{CloseCode, Decoder, DecoderConfig, Message, Role};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::task::{spawn_blocking, yield_now};
use tokio::time::{Instant, Sleep, sleep_until, timeout, timeout_at};

use crate::access_log::Visitor;
use crate::admission::ConnectionPermit;
use crate::backlog::BacklogWatch;
use crate::client_address::Source;
use crate::clock::unix_now;
use crate::handshake::{Answer, CONTINUE, Reply, status_of, write_call_response};
use crate::management::IncomingCall;
use crate::metrics::{self, ConnectionEnd, ConnectionRefusal, OpenConnection};
use crate::outbox::Outbox;
use crate::session::Phase;
use crate::stream::Stream;
use crate::worker::{Blocked, Conn, Registration, Worker};

const MESSAGES_PER_TURN: usize = 32;
const SLICES_PER_WRITE: usize = 64;
const HEAD_READ_BYTES: usize = 1024;
const CLOSE_FLUSH_TIMEOUT: Duration = Duration::from_secs(5);
const LINGER_TIMEOUT: Duration = Duration::from_secs(1);
const LINGER_BYTES: usize = 256 * 1024;

pub fn serve(
    worker: Rc<Worker>,
    stream: Stream,
    peer: Source,
    permit: ConnectionPermit,
) -> impl Future<Output = ()> {
    let greeting = Box::pin(greet(Rc::clone(&worker), stream, peer, permit));
    async move {
        if let Some(opened) = greeting.await {
            converse(worker, peer, opened).await;
        }
    }
}

async fn greet(
    worker: Rc<Worker>,
    mut stream: Stream,
    peer: Source,
    mut permit: ConnectionPermit,
) -> Option<Box<Opened>> {
    stream.send_small_writes_at_once();
    let limits = &worker.shared().limits;
    let handshake_timeout = Duration::from_secs(limits.handshake_timeout_secs);
    let deadline = Instant::now() + handshake_timeout;
    let greeting = timeout_at(
        deadline,
        shake_hands(&worker, &mut stream, peer, &mut permit),
    )
    .await;
    match greeting {
        Ok(Ok(Greeting::Upgraded(upgraded))) => {
            return Some(Box::new(Opened {
                stream,
                permit,
                upgraded,
            }));
        }
        Ok(Ok(Greeting::Answered { head, body })) => {
            let answering = async {
                stream.write_all(&head).await?;
                stream.write_all(body).await
            };
            if let Ok(Ok(())) = timeout_at(deadline, answering).await {
                finish_writing(stream).await;
            }
        }
        Ok(Ok(Greeting::Called(called))) => {
            answer_call(&worker, stream, called, handshake_timeout).await;
        }
        Ok(Err(error)) => {
            metrics::count_refused_connection(ConnectionRefusal::HandshakeBroken);
            tracing::debug!(%peer, %error, "connection broke during the handshake");
        }
        Err(_) => {
            metrics::count_refused_connection(ConnectionRefusal::HandshakeTimedOut);
            tracing::debug!(%peer, "handshake did not finish in time");
        }
    }
    None
}

async fn converse(worker: Rc<Worker>, peer: Source, opened: Box<Opened>) {
    let Registered {
        permit: _permit,
        registration,
        stream,
        early_bytes,
    } = opened.register_with(&worker);
    let open_connection = OpenConnection::begin();
    worker.close_if_blocked(&registration.conn);
    let conn = registration.conn.client.conn;
    tracing::debug!(%peer, conn, "connection opened");
    let mut connection = Connection::new(&worker, &registration.conn, stream, early_bytes);
    let ending = connection.run().await;
    let Connection {
        stream,
        submission_wait,
        ..
    } = connection;
    tracing::debug!(%peer, conn, ?ending, "connection closed");
    registration.record_end(ending.label().name());
    open_connection.end(ending.label());
    registration.end_subscriptions();
    let close = async {
        if ending == Ending::Closed {
            Box::pin(finish_writing(stream)).await;
        }
    };
    let hand_over_the_last_event = async {
        if let Some(wait) = submission_wait {
            wait.await;
        }
    };
    tokio::join!(close, hand_over_the_last_event);
}

struct Opened {
    stream: Stream,
    permit: ConnectionPermit,
    upgraded: Upgraded,
}

impl Opened {
    fn register_with(self: Box<Self>, worker: &Rc<Worker>) -> Registered {
        let Self {
            stream,
            permit,
            upgraded,
        } = *self;
        let registration = worker.register(
            upgraded.source,
            permit.source_load(),
            permit.quota(),
            upgraded.visitor.as_ref(),
        );
        Registered {
            registration,
            stream,
            early_bytes: upgraded.early_bytes,
            permit,
        }
    }
}

struct Registered {
    registration: Registration,
    stream: Stream,
    early_bytes: Vec<u8>,
    permit: ConnectionPermit,
}

struct Upgraded {
    early_bytes: Vec<u8>,
    source: Source,
    visitor: Option<Visitor>,
}

struct Called {
    call: IncomingCall,
    body: Vec<u8>,
    source: Source,
    visitor: Option<Visitor>,
}

enum Greeting<'w> {
    Upgraded(Upgraded),
    Answered { head: Vec<u8>, body: &'w [u8] },
    Called(Called),
}

async fn shake_hands<'w>(
    worker: &'w Worker,
    stream: &mut Stream,
    peer: Source,
    permit: &mut ConnectionPermit,
) -> io::Result<Greeting<'w>> {
    let rules = &worker.shared().rules;
    let mut head = Vec::new();
    let mut out = Vec::new();
    let reply = loop {
        let room = rules.max_head_bytes().saturating_sub(head.len());
        head.reserve(room.min(HEAD_READ_BYTES));
        let read_from = head.len();
        if stream.read_buf(&mut (&mut head).limit(room)).await? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let ended_a_line = head
            .get(read_from..)
            .is_some_and(|added| added.contains(&b'\n'));
        if !ended_a_line && head.len() < rules.max_head_bytes() {
            continue;
        }
        let admit = |source| permit.count_against(source);
        if let Some(reply) = rules.answer(&head, peer, admit, &mut out) {
            break reply;
        }
    };
    let Reply { answer, visit } = reply;
    if !matches!(answer, Answer::Called(_)) {
        metrics::count_http_response(status_of(&out));
    }
    let source = visit.source;
    let visitor = match (worker.access_log(), answer) {
        (None, _) => None,
        (Some(_), Answer::Upgraded { .. } | Answer::Called(_)) => Some(Visitor::from(&visit)),
        (Some(log), Answer::Finished | Answer::FinishedWithSharedBody(_)) => {
            if let Some(status) = status_of(&out) {
                log.answered(&visit, status);
            }
            None
        }
    };
    Ok(match answer {
        Answer::Finished => Greeting::Answered {
            head: out,
            body: &[],
        },
        Answer::FinishedWithSharedBody(body) => Greeting::Answered { head: out, body },
        Answer::Called(call) => Greeting::Called(Called {
            body: read_body(stream, &call, &head).await?,
            call,
            source,
            visitor,
        }),
        Answer::Upgraded { head_len } => {
            stream.write_all(&out).await?;
            Greeting::Upgraded(Upgraded {
                early_bytes: head.split_off(head_len.min(head.len())),
                source,
                visitor,
            })
        }
    })
}

async fn read_body(stream: &mut Stream, call: &IncomingCall, head: &[u8]) -> io::Result<Vec<u8>> {
    let early = head.get(call.head_len..).unwrap_or_default();
    let mut body = Vec::with_capacity(call.body_len);
    body.extend_from_slice(early.get(..call.body_len).unwrap_or(early));
    if call.waits_for_permission && body.is_empty() && call.body_len > 0 {
        stream.write_all(CONTINUE).await?;
    }
    while body.len() < call.body_len {
        let room = call.body_len - body.len();
        if stream.read_buf(&mut (&mut body).limit(room)).await? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
    }
    Ok(body)
}

async fn answer_call(worker: &Worker, mut stream: Stream, called: Called, write_timeout: Duration) {
    let Some(management) = worker.shared().rules.management.clone() else {
        return;
    };
    let Called {
        call,
        body,
        source,
        visitor,
    } = called;
    let eraser = worker.eraser();
    let store = worker.store().clone();
    let answering = spawn_blocking(move || {
        management.answer(&call, &body, source, unix_now(), &eraser, &store)
    });
    let outcome = match answering.await {
        Ok(outcome) => outcome,
        Err(error) => {
            return tracing::error!(%error, "a call of the management API stopped unexpectedly");
        }
    };
    metrics::count_http_response(Some(outcome.status));
    metrics::count_management_call(outcome.counted_as);
    if outcome.has_blocked_a_source {
        worker.close_blocked_connections_everywhere().await;
    }
    if let Some(log) = worker.access_log() {
        if let Some(visitor) = visitor {
            log.answered_call(source, visitor, outcome.status);
        }
        if let Some(change) = &outcome.change {
            log.changed(source, change);
        }
    }
    let mut out = Vec::new();
    if let Err(error) = write_call_response(&mut out, outcome.status, &outcome.json) {
        return tracing::error!(%error, "cannot build a response of the management API");
    }
    if let Ok(Ok(())) = timeout(write_timeout, stream.write_all(&out)).await {
        finish_writing(stream).await;
    }
}

pub async fn finish_writing(mut stream: Stream) {
    if stream.shutdown().await.is_err() {
        return;
    }
    let _ = timeout(LINGER_TIMEOUT, async {
        let mut discarded = 0;
        let mut buffer = [0; 1024];
        while discarded < LINGER_BYTES {
            match stream.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(len) => discarded += len,
            }
        }
    })
    .await;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ending {
    Closed,
    PeerLeft,
    Broken,
    TooSlow,
    CloseTimedOut,
}

impl Ending {
    fn label(self) -> ConnectionEnd {
        match self {
            Self::Closed => ConnectionEnd::Closed,
            Self::PeerLeft => ConnectionEnd::PeerLeft,
            Self::Broken => ConnectionEnd::Broken,
            Self::TooSlow => ConnectionEnd::TooSlow,
            Self::CloseTimedOut => ConnectionEnd::CloseTimedOut,
        }
    }
}

enum Step {
    GiveWay,
    End(Ending),
}

type Wait<'w> = Pin<Box<dyn Future<Output = ()> + 'w>>;

fn finish_if_ready(wait: &mut Option<Wait<'_>>, cx: &mut Context<'_>) {
    if let Some(waiting) = wait
        && waiting.as_mut().poll(cx).is_ready()
    {
        *wait = None;
    }
}

#[derive(Default)]
struct Unprocessed {
    bytes: Vec<u8>,
    start: usize,
}

impl Unprocessed {
    fn is_empty(&self) -> bool {
        self.start >= self.bytes.len()
    }

    fn keep(&mut self, rest: &[u8]) {
        self.bytes = rest.to_vec();
        self.start = 0;
    }
}

#[derive(Debug, Clone, Copy)]
struct Timing {
    ping_interval: Duration,
    idle_timeout: Duration,
    message_timeout: Duration,
}

#[derive(Debug, Clone, Copy)]
struct UnfinishedMessage {
    number: u32,
    since: Instant,
}

struct Connection<'w> {
    worker: &'w Worker,
    conn: &'w Conn,
    stream: Stream,
    decoder: Option<Decoder>,
    unprocessed: Unprocessed,
    timing: Timing,
    last_heard: Instant,
    next_ping: Instant,
    unfinished_message: Option<UnfinishedMessage>,
    close_deadline: Option<Instant>,
    backlog: BacklogWatch,
    submission_wait: Option<Wait<'w>>,
    query_wait: Option<Wait<'w>>,
}

impl<'w> Connection<'w> {
    fn new(worker: &'w Worker, conn: &'w Conn, stream: Stream, early_bytes: Vec<u8>) -> Self {
        let limits = &worker.shared().limits;
        let timing = Timing {
            ping_interval: Duration::from_secs(limits.ping_interval_secs),
            idle_timeout: Duration::from_secs(limits.idle_timeout_secs),
            message_timeout: Duration::from_secs(limits.message_timeout_secs),
        };
        let now = Instant::now();
        Self {
            worker,
            conn,
            stream,
            decoder: Some(Decoder::new(DecoderConfig {
                role: Role::Server,
                max_message_bytes: limits.max_message_bytes,
                accept_rsv1: false,
            })),
            unprocessed: Unprocessed {
                bytes: early_bytes,
                start: 0,
            },
            timing,
            last_heard: now,
            next_ping: now + timing.ping_interval,
            unfinished_message: None,
            close_deadline: None,
            backlog: BacklogWatch::new(
                limits.send_buffer_bytes,
                Duration::from_secs(limits.send_buffer_grace_secs),
            ),
            submission_wait: None,
            query_wait: None,
        }
    }

    async fn run(&mut self) -> Ending {
        let mut timer = pin!(sleep_until(self.next_deadline()));
        loop {
            match poll_fn(|cx| self.poll_step(cx, timer.as_mut())).await {
                Step::GiveWay => yield_now().await,
                Step::End(ending) => return ending,
            }
        }
    }

    fn poll_step(&mut self, cx: &mut Context<'_>, mut timer: Pin<&mut Sleep>) -> Poll<Step> {
        self.conn.wake_with(cx.waker());
        let mut messages_left = MESSAGES_PER_TURN;
        loop {
            self.say_goodbye_when_stopping();
            if self.poll_write(cx).is_err() {
                return Poll::Ready(Step::End(Ending::Broken));
            }
            if let Some(ending) = self.ending() {
                return Poll::Ready(Step::End(ending));
            }
            finish_if_ready(&mut self.submission_wait, cx);
            finish_if_ready(&mut self.query_wait, cx);
            let worker = self.worker;
            let job = self.conn.session.borrow_mut().take_job_if_ready();
            if let Some(refused) = job.and_then(|job| worker.try_query(job)) {
                self.query_wait = Some(Box::pin(worker.query_when_free(refused)));
                continue;
            }

            if self.conn.session.borrow_mut().register_some(worker) {
                return Poll::Ready(Step::GiveWay);
            }

            if self.may_read() {
                if messages_left == 0 {
                    return Poll::Ready(Step::GiveWay);
                }
                match self.poll_read(cx, &mut messages_left) {
                    Poll::Ready(Received::Processed) => continue,
                    Poll::Ready(Received::Blocked(blocked)) => {
                        let submission = worker.submit_blocked(self.conn.client, blocked);
                        self.submission_wait = Some(Box::pin(submission));
                        continue;
                    }
                    Poll::Ready(Received::End(ending)) => {
                        return Poll::Ready(Step::End(ending));
                    }
                    Poll::Pending => {}
                }
            }

            let deadline = self.next_deadline();
            if deadline < timer.deadline() {
                timer.as_mut().reset(deadline);
            }
            if timer.as_mut().poll(cx).is_pending() {
                return Poll::Pending;
            }
            self.on_timer(Instant::now());
            timer.as_mut().reset(self.next_deadline());
        }
    }

    fn say_goodbye_when_stopping(&self) {
        let mut session = self.conn.session.borrow_mut();
        if self.worker.is_stopping() && !session.is_waiting_for_receipts() {
            session.begin_close(self.worker, Some(CloseCode::GOING_AWAY), "shutting down");
        }
    }

    fn ending(&mut self) -> Option<Ending> {
        let mut session = self.conn.session.borrow_mut();
        match session.phase() {
            Phase::Open => {
                let delivery_bytes = session.outbox().delivery_bytes();
                if self.backlog.is_hopeless(delivery_bytes, Instant::now()) {
                    session.abandon(self.worker);
                    return Some(Ending::TooSlow);
                }
                None
            }
            Phase::Abandoned => Some(Ending::TooSlow),
            Phase::Closing => {
                self.decoder = None;
                self.unprocessed = Unprocessed::default();
                let deadline = *self
                    .close_deadline
                    .get_or_insert_with(|| Instant::now() + CLOSE_FLUSH_TIMEOUT);
                if session.outbox_mut().is_empty() {
                    Some(Ending::Closed)
                } else if Instant::now() >= deadline {
                    Some(Ending::CloseTimedOut)
                } else {
                    None
                }
            }
        }
    }

    fn may_read(&self) -> bool {
        let session = self.conn.session.borrow();
        session.phase() == Phase::Open
            && !self.worker.is_stopping()
            && self.submission_wait.is_none()
            && self.query_wait.is_none()
            && session.accepts_messages()
    }

    fn next_deadline(&self) -> Instant {
        if let Some(deadline) = self.close_deadline {
            return deadline;
        }
        let idle = self.last_heard + self.timing.idle_timeout;
        let message = self
            .unfinished_message
            .map(|unfinished| unfinished.since + self.timing.message_timeout);
        let sync = self.conn.session.borrow().next_sync_deadline(self.worker);
        [message, self.backlog.deadline(), sync]
            .into_iter()
            .flatten()
            .fold(self.next_ping.min(idle), Instant::min)
    }

    fn on_timer(&mut self, now: Instant) {
        if self.close_deadline.is_some() {
            return;
        }
        let is_paused = !self.may_read();
        let mut session = self.conn.session.borrow_mut();
        if now >= self.last_heard + self.timing.idle_timeout {
            let is_our_own_delay = is_paused && session.outbox().is_empty();
            if !is_our_own_delay {
                session.begin_close(
                    self.worker,
                    Some(CloseCode::POLICY_VIOLATION),
                    "nothing was received for too long",
                );
                return;
            }
            self.last_heard = now;
        }
        if let Some(unfinished) = &mut self.unfinished_message
            && now >= unfinished.since + self.timing.message_timeout
        {
            if is_paused {
                unfinished.since = now;
            } else {
                session.begin_close(
                    self.worker,
                    Some(CloseCode::POLICY_VIOLATION),
                    "a message took too long to arrive",
                );
                return;
            }
        }
        session.on_sync_timer(self.worker, now);
        if now >= self.next_ping {
            session.send_ping();
            self.next_ping = now + self.timing.ping_interval;
        }
    }

    fn poll_write(&mut self, cx: &mut Context<'_>) -> io::Result<()> {
        let mut session = self.conn.session.borrow_mut();
        let outbox = session.outbox_mut();
        let was_stuck = outbox.left_by_last_write() > 0;
        let wrote_any = write_outbox(&mut self.stream, outbox, cx)?;
        outbox.finish_write_attempt();
        if wrote_any && was_stuck {
            self.last_heard = Instant::now();
        }
        Ok(())
    }

    fn poll_read(&mut self, cx: &mut Context<'_>, messages_left: &mut usize) -> Poll<Received> {
        if !self.unprocessed.is_empty() {
            let mut unprocessed = std::mem::take(&mut self.unprocessed);
            let input = unprocessed
                .bytes
                .get_mut(unprocessed.start..)
                .unwrap_or_default();
            let (received, rest) = self.process(input, messages_left);
            if rest > 0 {
                unprocessed.start = unprocessed.bytes.len() - rest;
                self.unprocessed = unprocessed;
            }
            return Poll::Ready(received);
        }

        let mut buffer = self.worker.read_buffer().borrow_mut();
        let mut read = ReadBuf::new(&mut buffer);
        match Pin::new(&mut self.stream).poll_read(cx, &mut read) {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(Err(_)) => return Poll::Ready(Received::End(Ending::Broken)),
            Poll::Ready(Ok(())) if read.filled().is_empty() => {
                return Poll::Ready(Received::End(Ending::PeerLeft));
            }
            Poll::Ready(Ok(())) => {}
        }
        self.last_heard = Instant::now();
        let input = read.filled_mut();
        let (received, rest) = self.process(input, messages_left);
        if rest > 0
            && let Some(rest) = read.filled().get(read.filled().len() - rest..)
        {
            self.unprocessed.keep(rest);
        }
        Poll::Ready(received)
    }

    fn process(&mut self, mut input: &mut [u8], messages_left: &mut usize) -> (Received, usize) {
        let Some(decoder) = &mut self.decoder else {
            return (Received::Processed, 0);
        };
        let mut session = self.conn.session.borrow_mut();
        let mut received = Received::Processed;
        while input.is_empty() || (*messages_left > 0 && session.accepts_messages()) {
            let message = match decoder.decode(&mut input) {
                Ok(Some(message)) => message,
                Ok(None) => break,
                Err(error) => {
                    session.begin_close(self.worker, Some(error.close_code()), "");
                    break;
                }
            };
            *messages_left = messages_left.saturating_sub(1);
            match message {
                Message::Text(text) => {
                    let submission = session.on_text(self.worker, text);
                    if let Some(submission) = submission
                        && let Err(blocked) =
                            self.worker
                                .try_submit(self.conn.client, session.quota(), submission)
                    {
                        received = Received::Blocked(blocked);
                        break;
                    }
                }
                Message::Binary(_) | Message::Compressed { .. } => {
                    session.on_unsupported_data();
                }
                Message::Ping(payload) => session.on_ping(payload),
                Message::Pong(_) => {}
                Message::Close(close) => {
                    session.begin_close(self.worker, close.map(|close| close.code), "");
                    break;
                }
            }
        }
        if session.phase() != Phase::Open {
            return (received, 0);
        }
        self.unfinished_message = decoder.unfinished_message().map(|number| {
            self.unfinished_message
                .filter(|known| known.number == number)
                .unwrap_or(UnfinishedMessage {
                    number,
                    since: self.last_heard,
                })
        });
        (received, input.len())
    }
}

enum Received {
    Processed,
    Blocked(Blocked),
    End(Ending),
}

fn write_outbox(
    stream: &mut Stream,
    outbox: &mut Outbox,
    cx: &mut Context<'_>,
) -> io::Result<bool> {
    let mut wrote_any = false;
    while !outbox.is_empty() {
        let mut slices = [IoSlice::new(&[]); SLICES_PER_WRITE];
        let filled = outbox.fill_slices(&mut slices);
        let slices = slices.get(..filled).unwrap_or_default();
        match Pin::new(&mut *stream).poll_write_vectored(cx, slices) {
            Poll::Pending => break,
            Poll::Ready(Ok(0)) => return Err(io::ErrorKind::WriteZero.into()),
            Poll::Ready(Ok(written)) => {
                outbox.advance(written);
                metrics::count_sent_bytes(written);
                wrote_any = true;
            }
            Poll::Ready(Err(error)) => return Err(error),
        }
    }
    Ok(wrote_any)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn future_bytes<F: Future>(
        _: impl Fn(Rc<Worker>, Stream, Source, ConnectionPermit) -> F,
    ) -> usize {
        size_of::<F>()
    }

    #[test]
    fn 待機中の接続の_future_に_ハンドシェイクと終了処理の領域を含めない() {
        let serving = future_bytes(serve);
        let connection = size_of::<Connection<'_>>();
        assert!(serving * 2 <= connection * 5, "{serving} {connection}");
        assert!(serving < future_bytes(greet), "{serving}");
    }
}
