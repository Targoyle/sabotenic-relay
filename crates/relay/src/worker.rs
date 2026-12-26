use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::task::Waker;
use std::time::Duration;

use sabotenic_proto::{Filter, MessageLimits};
use sabotenic_store::{ReadRules, Store, Viewer};
use sabotenic_subs::{SubIndex, count_values};
use sabotenic_ws::CloseCode;
use tokio::sync::{Notify, mpsc};
use tokio::task::{spawn_local, yield_now};
use tokio::time::{Instant, sleep};

use crate::access_log::{AccessLog, Visitor};
use crate::admission::Admission;
use crate::client_address::Source;
use crate::config::{Auth, Config, Limits, Nips};
use crate::erasure::Eraser;
use crate::flow::{
    Client, ConnId, Delivery, EventBudget, EventReservation, Inbox, IncomingEvent, LiveEvent,
    Submitter, WorkerIndex, WriterTask,
};
use crate::free_space::FreeSpace;
use crate::groups::LiveGroups;
use crate::handshake::HandshakeRules;
use crate::job_queue::JobSender;
use crate::listen::ConnectionSource;
use crate::load::SourceLoad;
use crate::membership::Application;
use crate::memory::{MemoryShare, MemoryTotal};
use crate::metrics::{self, ConnectionEnd};
use crate::moderation::Moderation;
use crate::query::QueryJob;
use crate::quota::Quota;
use crate::refused_events::RefusedEvents;
use crate::search::SearchIndex;
use crate::session::{Session, Submission};
use crate::sync::SyncRules;

const READ_BUFFER_BYTES: usize = 64 * 1024;
const INBOX_MESSAGES_PER_TURN: usize = 64;
const STEPS_PER_TURN: usize = 16;
const UNSENT_BYTES_PER_TURN: usize = 256 * 1024;
const TIDY_STEPS_PER_TURN: usize = 500;
const TIDY_TURNS_BEFORE_REFUSAL: usize = 8;
const MOST_VALUES_REGISTERED_AT_ONCE: usize = 500;
const REGISTRATION_STEPS_PER_TURN: usize = 500;
const MEMORY_WARNING_INTERVAL: Duration = Duration::from_secs(60);
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);
const ENDED_BY_FORCE: &str = ConnectionEnd::Aborted.name();
const BLOCKED_SOURCE: &str = "blocked: this address is blocked";

#[derive(Debug)]
pub struct Shared {
    pub config: Config,
    pub limits: Arc<Limits>,
    pub message_limits: MessageLimits,
    pub read_rules: ReadRules,
    pub groups: Option<Arc<LiveGroups>>,
    pub rules: HandshakeRules,
    pub store: Store,
    pub search: Option<Arc<SearchIndex>>,
    pub admission: Arc<Admission>,
    pub event_budget: EventBudget,
    pub free_space: FreeSpace,
    pub send_memory: MemoryTotal,
    pub subscription_memory: MemoryTotal,
    pub syncs: SyncRules,
    pub refused_events: RefusedEvents,
    pub access_log: Option<AccessLog>,
    #[cfg(unix)]
    pub wanted_profiles: Option<crate::wanted_profiles::Notifier>,
    pub membership_requests: Option<std::sync::mpsc::Sender<Application>>,
    pub inboxes: Vec<mpsc::Sender<Inbox>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SubKey {
    pub conn: ConnId,
    pub slot: usize,
}

pub struct Conn {
    pub client: Client,
    pub session: RefCell<Session>,
    waker: Cell<Option<Waker>>,
}

impl Conn {
    pub fn wake_with(&self, waker: &Waker) {
        let kept = self.waker.take().filter(|kept| kept.will_wake(waker));
        self.waker.set(Some(kept.unwrap_or_else(|| waker.clone())));
    }

    fn wake(&self) {
        if let Some(waker) = self.waker.take() {
            waker.wake_by_ref();
            self.waker.set(Some(waker));
        }
    }
}

pub struct Seat {
    pub index: WorkerIndex,
    pub shared: Arc<Shared>,
    pub inbox: mpsc::Receiver<Inbox>,
    pub source: ConnectionSource,
    pub writer: std::sync::mpsc::Sender<WriterTask>,
    pub queries: JobSender<QueryJob>,
}

#[derive(Debug, Clone, Copy, Default)]
struct Turn {
    steps: usize,
    most_unsent_bytes: usize,
}

pub struct Worker {
    index: WorkerIndex,
    shared: Arc<Shared>,
    writer: std::sync::mpsc::Sender<WriterTask>,
    queries: JobSender<QueryJob>,
    read_buffer: RefCell<Box<[u8]>>,
    conns: RefCell<HashMap<ConnId, Rc<Conn>>>,
    subs: RefCell<SubIndex<SubKey>>,
    subs_memory: RefCell<MemoryShare>,
    subs_are_untidy: Notify,
    next_conn: Cell<ConnId>,
    is_stopping: Cell<bool>,
    last_conn_left: Notify,
    turn: Cell<Turn>,
    warned_of_memory_at: Cell<Option<Instant>>,
}

pub struct UndeliveredBroadcast {
    delivery: Arc<Delivery>,
    full_inboxes: Vec<WorkerIndex>,
}

pub enum Blocked {
    OnBudget(Box<Submission>, Quota),
    OnInboxes(UndeliveredBroadcast),
}

pub async fn run_worker(seat: Seat) {
    let Seat {
        index,
        shared,
        mut inbox,
        source,
        writer,
        queries,
    } = seat;
    let worker = Rc::new(Worker::new(index, shared, writer, queries));
    let accepting = spawn_local(source.run(Rc::clone(&worker)));
    let tidying = spawn_local({
        let worker = Rc::clone(&worker);
        async move { worker.keep_subs_tidy().await }
    });

    let mut messages = Vec::with_capacity(INBOX_MESSAGES_PER_TURN);
    while !worker.is_stopping() && worker.serve_inbox(&mut inbox, &mut messages).await {}

    accepting.abort();
    let keep_serving = async { while worker.serve_inbox(&mut inbox, &mut messages).await {} };
    let everyone_left = async {
        while !worker.conns.borrow().is_empty() {
            worker.last_conn_left.notified().await;
        }
    };
    tokio::select! {
        () = keep_serving => {}
        () = everyone_left => {}
        () = sleep(SHUTDOWN_GRACE) => {
            let left = worker.conns.borrow().len();
            tracing::warn!(left, "dropped connections that did not finish closing");
        }
    }
    tidying.abort();
}

impl Worker {
    fn new(
        index: WorkerIndex,
        shared: Arc<Shared>,
        writer: std::sync::mpsc::Sender<WriterTask>,
        queries: JobSender<QueryJob>,
    ) -> Self {
        Self {
            index,
            subs_memory: RefCell::new(shared.subscription_memory.share()),
            shared,
            writer,
            queries,
            read_buffer: RefCell::new(vec![0; READ_BUFFER_BYTES].into_boxed_slice()),
            conns: RefCell::new(HashMap::new()),
            subs: RefCell::new(SubIndex::tidied_by_caller()),
            subs_are_untidy: Notify::new(),
            next_conn: Cell::new(0),
            is_stopping: Cell::new(false),
            last_conn_left: Notify::new(),
            turn: Cell::default(),
            warned_of_memory_at: Cell::new(None),
        }
    }

    pub fn index(&self) -> WorkerIndex {
        self.index
    }

    pub fn shared(&self) -> &Shared {
        &self.shared
    }

    pub fn store(&self) -> &Store {
        &self.shared.store
    }

    pub fn search(&self) -> Option<&Arc<SearchIndex>> {
        self.shared.search.as_ref()
    }

    pub fn access_log(&self) -> Option<&AccessLog> {
        self.shared.access_log.as_ref()
    }

    #[cfg(unix)]
    pub fn note_wanted_profiles(&self, filters: &[Filter]) {
        if let Some(notifier) = &self.shared.wanted_profiles {
            notifier.notify_of(filters);
        }
    }

    #[cfg(not(unix))]
    pub fn note_wanted_profiles(&self, _filters: &[Filter]) {}

    pub fn send_memory(&self) -> &MemoryTotal {
        &self.shared.send_memory
    }

    pub fn subscription_memory(&self) -> &MemoryTotal {
        &self.shared.subscription_memory
    }

    pub fn moderation(&self) -> &Moderation {
        &self.shared.rules.moderation
    }

    pub fn eraser(&self) -> Eraser {
        Eraser::new(self.writer.clone())
    }

    pub fn close_if_blocked(&self, conn: &Conn) {
        if self.moderation().blocks(conn.client.source) {
            let mut session = conn.session.borrow_mut();
            session.begin_close(self, Some(CloseCode::POLICY_VIOLATION), BLOCKED_SOURCE);
            conn.wake();
        }
    }

    pub async fn close_blocked_connections_everywhere(&self) {
        for inbox in &self.shared.inboxes {
            let _ = inbox.send(Inbox::CloseBlocked).await;
        }
    }

    pub fn nips(&self) -> &Nips {
        &self.shared.config.nips
    }

    pub fn auth(&self) -> &Auth {
        &self.shared.config.auth
    }

    pub fn groups(&self) -> Option<&LiveGroups> {
        self.shared.groups.as_deref()
    }

    pub fn read_rules(&self) -> &ReadRules {
        &self.shared.read_rules
    }

    pub fn message_limits(&self) -> &MessageLimits {
        &self.shared.message_limits
    }

    pub fn is_stopping(&self) -> bool {
        self.is_stopping.get()
    }

    pub fn read_buffer(&self) -> &RefCell<Box<[u8]>> {
        &self.read_buffer
    }

    pub fn subscribe(&self, key: SubKey, filters: &[Filter]) {
        let mut subs = self.subs.borrow_mut();
        subs.insert(key, filters);
        self.note_changed_subs(&mut subs);
    }

    pub fn registers_at_once(filters: &[Filter]) -> bool {
        let live = filters.iter().filter(|filter| filter.search.is_none());
        live.map(|filter| count_values(std::slice::from_ref(filter)))
            .sum::<usize>()
            <= MOST_VALUES_REGISTERED_AT_ONCE
    }

    pub fn subscribe_some(&self, key: SubKey, filters: &[Filter]) -> bool {
        let mut subs = self.subs.borrow_mut();
        let inserted = subs.insert_some(key, filters, REGISTRATION_STEPS_PER_TURN);
        self.note_changed_subs(&mut subs);
        inserted.is_some()
    }

    pub fn unsubscribe(&self, key: SubKey) {
        let mut subs = self.subs.borrow_mut();
        subs.remove(&key);
        self.note_changed_subs(&mut subs);
    }

    fn note_changed_subs(&self, subs: &mut SubIndex<SubKey>) {
        self.note_subs_memory(subs);
        if subs.tidy(0) {
            self.subs_are_untidy.notify_one();
        }
    }

    async fn keep_subs_tidy(&self) {
        loop {
            self.subs_are_untidy.notified().await;
            while self.tidy_subs_for_a_turn() {
                yield_now().await;
            }
        }
    }

    fn tidy_subs_for_a_turn(&self) -> bool {
        let mut subs = self.subs.borrow_mut();
        if !subs.tidy(0) {
            return false;
        }
        let is_left = subs.tidy(TIDY_STEPS_PER_TURN);
        self.note_subs_memory(&subs);
        is_left
    }

    fn note_subs_memory(&self, subs: &SubIndex<SubKey>) {
        let in_use = subs.memory_in_use();
        self.subs_memory.borrow_mut().set(in_use);
        metrics::note_subscription_index_bytes(in_use);
    }

    pub fn has_room_for_subscriptions(&self) -> bool {
        let limit = self.shared.config.max_subscription_memory();
        let mut turns = 0;
        while self.subscription_memory().used() >= limit
            && turns < TIDY_TURNS_BEFORE_REFUSAL
            && self.tidy_subs_for_a_turn()
        {
            turns += 1;
        }
        self.subscription_memory().used() < limit
    }

    pub fn register(
        self: &Rc<Self>,
        source: Source,
        source_load: SourceLoad,
        quota: Quota,
        visitor: Option<&Visitor>,
    ) -> Registration {
        let id = self.next_conn.get();
        self.next_conn.set(id + 1);
        let client = Client {
            worker: self.index,
            conn: id,
            source,
        };
        let mut session = Session::new(
            client,
            Arc::clone(&self.shared.limits),
            self.shared.config.storage.query_slice_bytes,
            self.send_memory(),
            source_load,
            quota,
            Viewer::new(self.read_rules().clone(), &[]),
        );
        session.challenge_if_unsent(self);
        let conn = Rc::new(Conn {
            client,
            session: RefCell::new(session),
            waker: Cell::new(None),
        });
        self.conns.borrow_mut().insert(id, Rc::clone(&conn));
        let recorded_since = self.access_log().zip(visitor).map(|(log, visitor)| {
            log.opened(client, visitor);
            Instant::now()
        });
        Registration {
            worker: Rc::clone(self),
            conn,
            recorded_since: Cell::new(recorded_since),
        }
    }

    async fn serve_inbox(
        &self,
        inbox: &mut mpsc::Receiver<Inbox>,
        messages: &mut Vec<Inbox>,
    ) -> bool {
        if messages.is_empty() && inbox.recv_many(messages, INBOX_MESSAGES_PER_TURN).await == 0 {
            return false;
        }
        for message in messages.drain(..) {
            self.on_inbox(message).await;
            self.count_step();
            self.cut_the_slowest_if_send_memory_is_short();
            self.give_way_if_due().await;
        }
        true
    }

    async fn on_inbox(&self, message: Inbox) {
        match message {
            Inbox::Written { receipts, delivery } => {
                for receipt in &receipts {
                    if let Some(conn) = self.find(receipt.conn) {
                        self.push_to(&conn, |session| session.on_receipt(receipt));
                    }
                }
                if let Some(delivery) = delivery {
                    self.deliver(&delivery).await;
                }
            }
            Inbox::Deliver(delivery) => self.deliver(&delivery).await,
            Inbox::Slice(slice) => {
                if let Some(conn) = self.find(slice.job.conn) {
                    self.push_to(&conn, |session| session.on_slice(self, *slice));
                }
            }
            Inbox::CloseBlocked => {
                for conn in self.conns.borrow().values() {
                    self.close_if_blocked(conn);
                }
            }
            Inbox::Shutdown => {
                self.is_stopping.set(true);
                for conn in self.conns.borrow().values() {
                    conn.wake();
                }
            }
        }
    }

    fn find(&self, id: ConnId) -> Option<Rc<Conn>> {
        self.conns.borrow().get(&id).cloned()
    }

    async fn deliver(&self, delivery: &Delivery) {
        let mut matched = Vec::new();
        for live in &delivery.events {
            self.give_way_if_due().await;
            self.deliver_one(live, &mut matched);
            self.count_step();
        }
    }

    fn deliver_one(&self, live: &LiveEvent, matched: &mut Vec<SubKey>) {
        matched.clear();
        self.subs.borrow_mut().find_matches(&live.event, matched);
        let is_restricted = self.read_rules().may_restrict(&live.event);
        let can_read =
            |conn: &Conn| !is_restricted || conn.session.borrow().viewer().can_read(&live.event);
        let conns = self.conns.borrow();
        let mut delivered = 0;
        for key in matched.iter() {
            if let Some(conn) = conns.get(&key.conn).filter(|conn| can_read(conn)) {
                self.push_to(conn, |session| session.deliver(self, key.slot, &live.body));
                delivered += 1;
            }
        }
        metrics::count_deliveries(delivered);
    }

    fn push_to(&self, conn: &Conn, push: impl FnOnce(&mut Session)) {
        let mut session = conn.session.borrow_mut();
        push(&mut session);
        let mut turn = self.turn.get();
        turn.most_unsent_bytes = turn
            .most_unsent_bytes
            .max(session.outbox().pushed_since_last_write());
        self.turn.set(turn);
        conn.wake();
    }

    fn count_step(&self) {
        let mut turn = self.turn.get();
        turn.steps += 1;
        self.turn.set(turn);
    }

    async fn give_way_if_due(&self) {
        let turn = self.turn.get();
        if turn.steps >= STEPS_PER_TURN || turn.most_unsent_bytes >= UNSENT_BYTES_PER_TURN {
            self.turn.set(Turn::default());
            yield_now().await;
        }
    }

    fn cut_the_slowest_if_send_memory_is_short(&self) {
        let used = self.send_memory().used();
        let limit = self.shared.config.max_send_memory();
        if used <= limit {
            return;
        }
        self.warn_of_memory(used);
        let fair_share = limit / self.shared.limits.max_connections.max(1);
        let slowest = self
            .conns
            .borrow()
            .values()
            .map(|conn| (conn.session.borrow().memory_held_by_slow_reading(), conn))
            .filter(|(held, _)| *held > fair_share)
            .max_by_key(|(held, _)| *held)
            .map(|(_, conn)| Rc::clone(conn));
        if let Some(conn) = slowest {
            conn.session.borrow_mut().abandon(self);
            conn.wake();
        }
    }

    fn warn_of_memory(&self, used: usize) {
        let now = Instant::now();
        let is_recent = self
            .warned_of_memory_at
            .get()
            .is_some_and(|at| now < at + MEMORY_WARNING_INTERVAL);
        if !is_recent {
            self.warned_of_memory_at.set(Some(now));
            tracing::warn!(
                used,
                "memory waiting to be sent exceeds the limit; dropping the slowest readers first"
            );
        }
    }

    pub fn try_submit(
        &self,
        client: Client,
        quota: &Quota,
        submission: Submission,
    ) -> Result<(), Blocked> {
        match quota.try_reserve(&self.shared.event_budget, submission.live_event()) {
            Ok(reservation) => self.launch(client, submission, reservation),
            Err(full) => {
                metrics::count_write_queue_wait(full);
                Err(Blocked::OnBudget(Box::new(submission), quota.clone()))
            }
        }
    }

    pub async fn submit_blocked(&self, client: Client, blocked: Blocked) {
        let undelivered = match blocked {
            Blocked::OnInboxes(undelivered) => undelivered,
            Blocked::OnBudget(submission, quota) => {
                let live = submission.live_event();
                let Some(reservation) = quota.reserve(&self.shared.event_budget, live).await else {
                    return;
                };
                match self.launch(client, *submission, reservation) {
                    Err(Blocked::OnInboxes(undelivered)) => undelivered,
                    Ok(()) | Err(Blocked::OnBudget(..)) => return,
                }
            }
        };
        for worker in undelivered.full_inboxes {
            if let Some(inbox) = self.shared.inboxes.get(worker) {
                let _ = inbox
                    .send(Inbox::Deliver(Arc::clone(&undelivered.delivery)))
                    .await;
            }
        }
    }

    fn launch(
        &self,
        client: Client,
        submission: Submission,
        reservation: EventReservation,
    ) -> Result<(), Blocked> {
        let asks_to_vanish = matches!(submission, Submission::Vanish(..));
        match submission {
            Submission::Write(live, charge) | Submission::Vanish(live, charge) => {
                let incoming = IncomingEvent {
                    submitter: Submitter::Client { client, charge },
                    live,
                    asks_to_vanish,
                    reservation,
                };
                match self.writer.send(incoming.into()) {
                    Ok(()) => metrics::count_requested_write(),
                    Err(_) => {
                        tracing::error!("cannot store an event because the writer has stopped");
                    }
                }
                Ok(())
            }
            Submission::Membership(live, charge) => {
                let application = Application {
                    client,
                    live,
                    charge,
                    reservation,
                };
                let desk = self.shared.membership_requests.as_ref();
                if desk.is_none_or(|desk| desk.send(application).is_err()) {
                    tracing::error!("cannot answer a request to join or leave the relay");
                }
                Ok(())
            }
            Submission::Broadcast(live) => self.broadcast(live, reservation),
        }
    }

    fn broadcast(&self, live: LiveEvent, reservation: EventReservation) -> Result<(), Blocked> {
        let delivery = Delivery::new(vec![live], vec![reservation]);
        let full_inboxes: Vec<WorkerIndex> = self
            .shared
            .inboxes
            .iter()
            .enumerate()
            .filter(|(_, inbox)| {
                matches!(
                    inbox.try_send(Inbox::Deliver(Arc::clone(&delivery))),
                    Err(mpsc::error::TrySendError::Full(_))
                )
            })
            .map(|(worker, _)| worker)
            .collect();
        if full_inboxes.is_empty() {
            Ok(())
        } else {
            Err(Blocked::OnInboxes(UndeliveredBroadcast {
                delivery,
                full_inboxes,
            }))
        }
    }

    pub fn try_query(&self, job: QueryJob) -> Option<QueryJob> {
        self.queries.try_send(job).err()
    }

    pub async fn query_when_free(&self, job: QueryJob) {
        self.queries.send(job).await;
    }
}

pub struct Registration {
    worker: Rc<Worker>,
    pub conn: Rc<Conn>,
    recorded_since: Cell<Option<Instant>>,
}

impl Registration {
    pub fn record_end(&self, reason: &'static str) {
        if let Some(since) = self.recorded_since.take()
            && let Some(log) = self.worker.access_log()
        {
            let received = self.conn.session.borrow().received();
            log.closed(
                self.conn.client,
                reason,
                since.elapsed().as_secs(),
                received,
            );
        }
    }

    pub fn end_subscriptions(&self) {
        self.conn.session.borrow_mut().end_everything(&self.worker);
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.record_end(ENDED_BY_FORCE);
        self.end_subscriptions();
        let mut conns = self.worker.conns.borrow_mut();
        conns.remove(&self.conn.client.conn);
        if conns.is_empty() {
            self.worker.last_conn_left.notify_one();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefMut;
    use std::cmp::Reverse;
    use std::future::poll_fn;
    use std::io::IoSlice;
    use std::net::IpAddr;
    use std::pin::pin;
    use std::task::Poll;

    use bytes::Bytes;
    use proptest::prelude::*;
    use sabotenic_proto::signing::SigningKey;
    use sabotenic_proto::{Event, TagFilter, hex};
    use sabotenic_store::{Completeness, StoreOptions};
    use sabotenic_ws::{Decoder, DecoderConfig, Message, Role, client};
    use serde_json::{Value, json};
    use socket2::SockRef;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::task::LocalSet;
    use tokio::time::timeout;

    use super::*;
    use crate::clock::unix_now;
    use crate::config::PublicUrl;
    use crate::connection::serve;
    use crate::country_rules::CountryRules;
    use crate::flow::EventBody;
    use crate::job_queue::{JobReceiver, job_queue};
    use crate::load::Load;
    use crate::metrics::Metrics;
    use crate::policy;
    use crate::query::{Slice, SliceEnd, SliceLimits, run_slice};
    use crate::read_rules::read_rules;
    use crate::stream::Stream;
    use crate::test_support::{TemporaryDir, country, country_database, temporary_dir};

    const PATIENCE: Duration = Duration::from_secs(20);
    const INBOX_MESSAGES: usize = 256;
    const SOCKET_BUFFER_BYTES: usize = 8 * 1024;
    const LARGE: usize = 100_000;
    const MASK: [u8; 4] = [1, 2, 3, 4];
    const PUBLIC_URL: &str = "wss://relay.example/";

    struct Stage {
        worker: Rc<Worker>,
        inbox: mpsc::Receiver<Inbox>,
        writer: std::sync::mpsc::Receiver<WriterTask>,
        queries: JobReceiver<QueryJob>,
        budget_of_others: EventBudget,
        _dir: TemporaryDir,
    }

    fn stage(adjust: impl FnOnce(&mut Config)) -> Stage {
        let dir = temporary_dir();
        let mut config = Config::default();
        config.server.workers = 1;
        config.storage.path = dir.path().join("db");
        config.limits.send_buffer_bytes = 4 * config.limits.max_message_bytes;
        config.limits.send_buffer_grace_secs = 3600;
        config.limits.max_connections_per_ip = 0;
        adjust(&mut config);
        let store = Store::open(&config.storage.path, &StoreOptions::new(8 << 20)).unwrap();
        let (inbox_sender, inbox) = mpsc::channel(INBOX_MESSAGES);
        let (writer_sender, writer) = std::sync::mpsc::channel();
        let (query_sender, queries) = job_queue(1);
        let shared = Arc::new(Shared {
            limits: Arc::new(config.limits.clone()),
            message_limits: policy::message_limits(&config),
            read_rules: read_rules(&config.nips),
            groups: None,
            rules: HandshakeRules::new(
                &config,
                Arc::new(Moderation::open(&config, None).unwrap()),
                CountryRules::load(&config.access).unwrap(),
                None,
            ),
            store,
            search: None,
            admission: Admission::new(&config.limits, config.storage.write_queue_bytes),
            event_budget: EventBudget::new(config.storage.write_queue_bytes),
            free_space: FreeSpace::default(),
            send_memory: MemoryTotal::default(),
            subscription_memory: MemoryTotal::default(),
            syncs: SyncRules::new(&config).unwrap(),
            refused_events: RefusedEvents::default(),
            access_log: None,
            #[cfg(unix)]
            wanted_profiles: None,
            membership_requests: None,
            inboxes: vec![inbox_sender],
            config,
        });
        Stage {
            worker: Rc::new(Worker::new(0, shared, writer_sender, query_sender)),
            inbox,
            writer,
            queries,
            budget_of_others: EventBudget::new(1 << 30),
            _dir: dir,
        }
    }

    fn run(test: impl Future<Output = ()>) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        LocalSet::new().block_on(&runtime, test);
    }

    impl Stage {
        fn serve_inbox_in_background(&mut self) {
            let (_, unused) = mpsc::channel(1);
            let mut inbox = std::mem::replace(&mut self.inbox, unused);
            let worker = Rc::clone(&self.worker);
            spawn_local(async move {
                let mut messages = Vec::new();
                while worker.serve_inbox(&mut inbox, &mut messages).await {}
            });
        }

        fn keep_subs_tidy_in_background(&self) {
            let worker = Rc::clone(&self.worker);
            spawn_local(async move { worker.keep_subs_tidy().await });
        }

        fn hand_out(&self, event: Event) {
            let mut json = Vec::new();
            event.write_json(&mut json);
            let body = EventBody::from_json(json, self.worker.send_memory());
            let live = LiveEvent { event, body };
            let reservation = Quota::unlimited()
                .try_reserve(&self.budget_of_others, &live)
                .unwrap();
            let delivery = Delivery::new(vec![live], vec![reservation]);
            self.worker.shared.inboxes[0]
                .try_send(Inbox::Deliver(delivery))
                .unwrap();
        }

        async fn finish_next_query(&self) {
            let job = self.next_query().await;
            self.finish_query(job);
        }

        async fn next_query(&self) -> QueryJob {
            let mut job = None;
            self.until("クエリが queue に入る", |stage| {
                job = stage.queries.try_recv();
                job.is_some()
            })
            .await;
            job.unwrap()
        }

        fn finish_query(&self, job: QueryJob) {
            let slice = Slice {
                job,
                frames: Bytes::new(),
                end: SliceEnd::Done,
                completeness: Completeness::Unknown,
            };
            self.worker.shared.inboxes[0]
                .try_send(Inbox::Slice(Box::new(slice)))
                .unwrap();
        }

        fn received_by_writer(&self) -> Option<Box<IncomingEvent>> {
            match self.writer.try_recv().ok()? {
                WriterTask::Store(incoming) => Some(incoming),
                WriterTask::Erase(order) => panic!("消去の依頼は届かないはず: {order:?}"),
            }
        }

        async fn next_for_writer(&self) -> Box<IncomingEvent> {
            let mut arrived = None;
            self.until("ライターへ届く", |stage| {
                arrived = stage.received_by_writer();
                arrived.is_some()
            })
            .await;
            arrived.unwrap()
        }

        fn conn(&self, id: ConnId) -> Option<Rc<Conn>> {
            self.worker.find(id)
        }

        fn left_unsent(&self, id: ConnId) -> usize {
            self.conn(id).map_or(0, |conn| {
                conn.session.borrow().outbox().left_by_last_write()
            })
        }

        async fn pile_up(&self, id: ConnId, kind: u16, bytes: usize) -> usize {
            let mut sent = 0;
            while self.left_unsent(id) <= bytes {
                self.hand_out(event(kind, sent, 20_000));
                sent += 1;
                sleep(Duration::from_millis(2)).await;
                assert!(sent < 1000 && self.conn(id).is_some());
            }
            usize::try_from(sent).unwrap()
        }

        async fn until(&self, what: &str, mut is_true: impl FnMut(&Self) -> bool) {
            let deadline = Instant::now() + PATIENCE;
            while !is_true(self) {
                assert!(
                    Instant::now() < deadline,
                    "制限時間内に条件を満たさない: {what}"
                );
                sleep(Duration::from_millis(5)).await;
            }
        }
    }

    fn pairs(authors: usize, kinds: u16) -> Value {
        let authors: Vec<String> = (0..authors).map(|i| format!("{i:064x}")).collect();
        json!({"authors": authors, "kinds": (0..kinds).collect::<Vec<_>>()})
    }

    fn event(kind: u16, created_at: u64, content_len: usize) -> Event {
        let content = "x".repeat(content_len);
        SigningKey::from_seed(1).sign_event(created_at, kind, vec![], content)
    }

    #[derive(Debug, PartialEq)]
    enum Seen {
        Text(Value),
        Ping,
        Closed,
    }

    struct Peer {
        id: ConnId,
        stream: TcpStream,
        decoder: Decoder,
        unread: Vec<u8>,
    }

    impl Peer {
        async fn join(stage: &Stage) -> Self {
            Self::join_worker(&stage.worker).await
        }

        async fn join_from(stage: &Stage, address: &str) -> Self {
            Self::enter(Self::knock_from(&stage.worker, address).await)
        }

        async fn join_worker(worker: &Rc<Worker>) -> Self {
            Self::enter(Self::knock(worker).await)
        }

        fn enter((id, stream, head): (ConnId, TcpStream, Vec<u8>)) -> Self {
            assert!(head.starts_with(b"HTTP/1.1 101 "));
            Self {
                id,
                stream,
                decoder: Decoder::new(DecoderConfig {
                    role: Role::Client,
                    ..DecoderConfig::default()
                }),
                unread: Vec::new(),
            }
        }

        async fn knock(worker: &Rc<Worker>) -> (ConnId, TcpStream, Vec<u8>) {
            Self::knock_from(worker, "127.0.0.1").await
        }

        async fn knock_from(worker: &Rc<Worker>, address: &str) -> (ConnId, TcpStream, Vec<u8>) {
            let from: IpAddr = address.parse().unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let (stream, accepted) = tokio::join!(TcpStream::connect(address), listener.accept());
            let (mut stream, (accepted, _)) = (stream.unwrap(), accepted.unwrap());
            for socket in [SockRef::from(&stream), SockRef::from(&accepted)] {
                socket.set_recv_buffer_size(SOCKET_BUFFER_BYTES).unwrap();
                socket.set_send_buffer_size(SOCKET_BUFFER_BYTES).unwrap();
            }
            let id = worker.next_conn.get();
            let permit = worker.shared.admission.enter().unwrap();
            let (accepted, from) = (Stream::Tcp(accepted), from.into());
            spawn_local(serve(Rc::clone(worker), accepted, from, permit));
            let request = b"GET / HTTP/1.1\r\nHost: x\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n";
            stream.write_all(request).await.unwrap();
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                head.push(stream.read_u8().await.unwrap());
            }
            (id, stream, head)
        }

        async fn subscribed_to(stage: &Stage, kind: u16) -> Self {
            let mut peer = Self::join(stage).await;
            peer.send(&json!(["REQ", "s", {"kinds": [kind], "limit": 0}]))
                .await;
            assert_eq!(peer.next().await, Seen::Text(json!(["EOSE", "s"])));
            peer
        }

        async fn send(&mut self, message: &Value) {
            let mut frame = Vec::new();
            client::encode_text(&mut frame, &message.to_string(), MASK);
            self.stream.write_all(&frame).await.unwrap();
        }

        async fn publish(&mut self, event: &Event) {
            let mut json = Vec::new();
            event.write_json(&mut json);
            let json: Value = serde_json::from_slice(&json).unwrap();
            self.send(&json!(["EVENT", json])).await;
        }

        async fn next(&mut self) -> Seen {
            loop {
                let before = self.unread.len();
                let mut input = &mut self.unread[..];
                let message = self.decoder.decode(&mut input).unwrap().map(|message| {
                    Some(match message {
                        Message::Text(text) => Seen::Text(serde_json::from_str(text).unwrap()),
                        Message::Ping(_) => Seen::Ping,
                        other => panic!("テキストか ping のはず: {other:?}"),
                    })
                });
                let rest = input.len();
                self.unread.drain(..before - rest);
                if let Some(Some(seen)) = message {
                    return seen;
                }
                let read = timeout(PATIENCE, self.stream.read_buf(&mut self.unread));
                match read.await.expect("制限時間内に受信するはず") {
                    Ok(0) | Err(_) => return Seen::Closed,
                    Ok(_) => {}
                }
            }
        }

        async fn next_text(&mut self) -> Value {
            loop {
                match self.next().await {
                    Seen::Text(text) => return text,
                    Seen::Ping => {}
                    Seen::Closed => panic!("切断されないはず"),
                }
            }
        }

        async fn expect_event(&mut self, event: &Event) {
            let message = self.next_text().await;
            assert_eq!(message[0], "EVENT");
            assert_eq!(message[2]["id"], hex::encode(&event.id));
        }

        async fn authenticate(&mut self, seed: u64) {
            let challenge = self.next_text().await;
            assert_eq!(challenge[0], "AUTH");
            let tags = [
                vec!["relay".to_owned(), PUBLIC_URL.to_owned()],
                vec![
                    "challenge".to_owned(),
                    challenge[1].as_str().unwrap().to_owned(),
                ],
            ];
            let answer =
                SigningKey::from_seed(seed).sign_event(unix_now(), 22242, tags.to_vec(), "");
            let mut json = Vec::new();
            answer.write_json(&mut json);
            let event: Value = serde_json::from_slice(&json).unwrap();
            self.send(&json!(["AUTH", event])).await;
            let ok = self.next_text().await;
            assert_eq!((&ok[0], &ok[2]), (&json!("OK"), &json!(true)), "{ok}");
        }

        async fn expect_pings(&mut self, mut count: usize) {
            while count > 0 {
                assert_eq!(self.next().await, Seen::Ping);
                count -= 1;
            }
        }
    }

    #[test]
    fn 読まない接続は猶予のあとに切れ_猶予のうちに読み始めた接続は残る() {
        const GRACE: Duration = Duration::from_secs(2);
        run(async {
            let mut stage = stage(|config| {
                config.limits.send_buffer_grace_secs = GRACE.as_secs();
            });
            stage.serve_inbox_in_background();
            let limit = stage.worker.shared.limits.send_buffer_bytes;
            let silent = Peer::subscribed_to(&stage, 1).await;
            let mut late = Peer::subscribed_to(&stage, 2).await;
            let first_over = Instant::now();
            stage.pile_up(silent.id, 1, limit).await;
            let last_under = Instant::now();
            let sent = stage.pile_up(late.id, 2, limit).await;

            sleep(GRACE / 4).await;
            assert!(stage.conn(silent.id).is_some());
            for _ in 0..sent {
                assert_eq!(late.next_text().await[0], "EVENT");
            }
            stage
                .until("読まない接続が切れる", |stage| {
                    stage.conn(silent.id).is_none()
                })
                .await;
            assert!(first_over.elapsed() >= GRACE);
            let waited = last_under.elapsed();
            assert!(waited < GRACE * 3, "{waited:?}");

            sleep(GRACE).await;
            let last = event(2, 1_000_000, 10);
            stage.hand_out(last.clone());
            late.expect_event(&last).await;
        });
    }

    #[test]
    fn 送信待ちの全体が上限を超えたら_つかんでいるメモリの大きい接続から一本ずつ切る() {
        run(async {
            let mut stage = stage(|config| {
                config.limits.max_send_memory_mib = 4;
                config.limits.max_connections = 40;
            });
            stage.serve_inbox_in_background();
            let mut peers = Vec::new();
            for (kind, bytes) in [(1, 200_000), (2, 400_000), (3, 40_000), (4, 300_000)] {
                let peer = Peer::subscribed_to(&stage, kind).await;
                stage.pile_up(peer.id, kind, bytes).await;
                peers.push((bytes, peer));
            }
            let alive = |stage: &Stage| -> Vec<usize> {
                peers
                    .iter()
                    .filter(|(_, peer)| stage.conn(peer.id).is_some())
                    .map(|(bytes, _)| *bytes)
                    .collect()
            };
            assert_eq!(alive(&stage).len(), 4);

            let mut used_elsewhere = stage.worker.send_memory().share();
            used_elsewhere.set(4 << 20);
            let mut expected = vec![200_000, 400_000, 40_000, 300_000];
            let mut by_size = expected.clone();
            by_size.sort_by_key(|bytes| Reverse(*bytes));
            for cut in &by_size[..3] {
                stage.hand_out(event(9, 0, 10));
                sleep(Duration::from_millis(50)).await;
                expected.retain(|bytes| bytes != cut);
                assert_eq!(alive(&stage), expected);
            }
            for _ in 0..5 {
                stage.hand_out(event(9, 0, 10));
            }
            sleep(Duration::from_millis(50)).await;
            assert_eq!(alive(&stage), [40_000]);
        });
    }

    #[test]
    fn インボックス処理は規定量または件数ごとに接続タスクへ譲る() {
        for (content_len, most_events) in [(LARGE, 3), (10, STEPS_PER_TURN)] {
            run(async {
                let mut stage = stage(|_| {});
                let listener = Peer::join(&stage).await;
                let conn = stage.conn(listener.id).unwrap();
                conn.session
                    .borrow_mut()
                    .on_text(&stage.worker, r#"["REQ","s",{"kinds":[1],"limit":0}]"#);
                sleep(Duration::from_millis(20)).await;
                for i in 0..100 {
                    stage.hand_out(event(1, i, content_len));
                }
                let mut messages = Vec::new();
                let mut serving = pin!(stage.worker.serve_inbox(&mut stage.inbox, &mut messages));
                let first = poll_fn(|cx| Poll::Ready(serving.as_mut().poll(cx))).await;
                assert!(first.is_pending());
                let pushed = conn.session.borrow().outbox().pushed_since_last_write();
                let one = content_len + 300;
                assert!(pushed > one, "{pushed}");
                assert!(pushed <= most_events * (one + 100), "{pushed}");
            });
        }
    }

    #[test]
    fn 応答を読まない接続からは_応答が_64_kib_たまったところで読むのを止める() {
        run(async {
            let stage = stage(|config| {
                config.limits.req_rate_per_sec = 0;
                config.limits.req_burst = 0;
            });
            let mut peer = Peer::join(&stage).await;
            let mut frame = Vec::new();
            client::encode_text(&mut frame, "x", MASK);
            let mut sent = 0;
            while timeout(Duration::from_millis(500), peer.stream.write_all(&frame))
                .await
                .is_ok()
            {
                sent += 1;
                assert!(sent < 1_000_000);
            }
            let conn = stage.conn(peer.id).unwrap();
            let waiting = conn.session.borrow().outbox().reply_bytes();
            assert!((60 * 1024..66 * 1024).contains(&waiting), "{waiting}");
            for _ in 0..sent {
                assert_eq!(peer.next_text().await[0], "NOTICE");
            }
        });
    }

    #[test]
    fn 遅い回線で受信を続ける接続は_ping_に応答できなくても無通信とみなさない() {
        run(async {
            let mut stage = stage(|config| {
                config.limits.ping_interval_secs = 1;
                config.limits.idle_timeout_secs = 2;
            });
            stage.serve_inbox_in_background();
            let mut peer = Peer::subscribed_to(&stage, 1).await;
            let sent = stage.pile_up(peer.id, 1, 400_000).await;
            for _ in 0..sent {
                assert_eq!(peer.next_text().await[0], "EVENT");
                sleep(Duration::from_millis(200)).await;
            }
            stage
                .until(
                    "何も受け取らず何も送らなければ切れる",
                    |stage| stage.conn(peer.id).is_none(),
                )
                .await;
        });
    }

    #[test]
    fn イベントバッファ枠が満杯でも配信と_ping_が届き_空き次第書き込みへ進む() {
        run(async {
            let mut stage = stage(|config| {
                config.storage.write_queue_bytes = 1024;
                config.limits.ping_interval_secs = 1;
                config.limits.idle_timeout_secs = 2;
            });
            stage.serve_inbox_in_background();
            let mut peer = Peer::subscribed_to(&stage, 1).await;
            let big = event(1, 1, 1000);
            let taken = {
                let body = EventBody::from_json(Vec::new(), &MemoryTotal::default());
                let live = LiveEvent {
                    event: big.clone(),
                    body,
                };
                stage
                    .worker
                    .shared
                    .event_budget
                    .try_reserve(live.memory_estimate())
                    .unwrap()
            };
            let mine = event(5000, 2, 10);
            let mut json = Vec::new();
            mine.write_json(&mut json);
            let json: Value = serde_json::from_slice(&json).unwrap();
            peer.send(&json!(["EVENT", json])).await;

            for i in 0..3 {
                peer.expect_pings(1).await;
                let fresh = event(1, 10 + i, 10);
                stage.hand_out(fresh.clone());
                peer.expect_event(&fresh).await;
            }
            assert!(stage.writer.try_recv().is_err());
            drop(taken);
            let arrived = stage.next_for_writer().await;
            assert_eq!(arrived.live.event.id, mine.id);
        });
    }

    fn queue_shared_by_events_like(event: &Event) -> usize {
        let mut json = Vec::new();
        event.write_json(&mut json);
        let live = LiveEvent {
            event: event.clone(),
            body: EventBody::from_json(json, &MemoryTotal::default()),
        };
        live.memory_estimate() * 8
    }

    #[test]
    fn 接続元の枠を使い切っても_ほかの接続元のイベントは待たずに進み_待機は届いた順に解ける() {
        run(async {
            let mine: Vec<Event> = (0..4).map(|n| event(5000, 10 + n, 1000)).collect();
            let mut stage = stage(|config| {
                config.storage.write_queue_bytes = queue_shared_by_events_like(&mine[0]);
                config.limits.ping_interval_secs = 1;
            });
            stage.serve_inbox_in_background();
            let mut busy = [
                Peer::join_from(&stage, "192.0.2.1").await,
                Peer::join_from(&stage, "192.0.2.1").await,
            ];
            let mut queued = Vec::new();
            for (n, event) in mine.iter().enumerate() {
                busy[n % 2].publish(event).await;
                sleep(Duration::from_millis(50)).await;
                queued.extend(stage.received_by_writer());
            }
            assert_eq!(queued.len(), 1);

            let mut other = Peer::join_from(&stage, "192.0.2.2").await;
            let theirs = event(5000, 20, 1000);
            other.publish(&theirs).await;
            queued.push(stage.next_for_writer().await);
            assert_eq!(queued[1].live.event.id, theirs.id);
            busy[1].expect_pings(1).await;
            assert!(stage.writer.try_recv().is_err());

            let mut arrived = queued.remove(0);
            for expected in &mine[1..] {
                assert!(stage.writer.try_recv().is_err());
                drop(arrived);
                arrived = stage.next_for_writer().await;
                assert_eq!(arrived.live.event.id, expected.id);
            }
        });
    }

    #[test]
    fn 接続元の枠を待つ間に切断されても_受信済みイベントを渡した後に枠をすべて返す() {
        run(async {
            let mine: Vec<Event> = (0..2).map(|n| event(5000, 10 + n, 1000)).collect();
            let mut stage = stage(|config| {
                config.storage.write_queue_bytes = queue_shared_by_events_like(&mine[0]);
                config.limits.ping_interval_secs = 1;
            });
            stage.serve_inbox_in_background();
            let mut peer = Peer::join_from(&stage, "2001:db8:1:2::1").await;
            for event in &mine {
                peer.publish(event).await;
            }
            let first = stage.next_for_writer().await;
            sleep(Duration::from_millis(100)).await;
            assert!(stage.writer.try_recv().is_err());
            let id = peer.id;
            drop(peer);
            sleep(Duration::from_millis(100)).await;
            drop(first);
            let second = stage.next_for_writer().await;
            assert_eq!(second.live.event.id, mine[1].id);
            stage
                .until("切断された接続が片付く", |stage| {
                    stage.conn(id).is_none()
                })
                .await;
            assert!(!stage.worker.shared.event_budget.is_unused());
            drop(second);
            assert!(stage.worker.shared.event_budget.is_unused());
            let mut again = Peer::join_from(&stage, "2001:db8:1:2::2").await;
            again.publish(&event(5000, 30, 1000)).await;
            stage.next_for_writer().await;
        });
    }

    #[test]
    fn クエリキューが満杯でも配信と_ping_が届き_空き次第クエリ実行へ進む() {
        run(async {
            let mut stage = stage(|config| {
                config.limits.ping_interval_secs = 1;
                config.limits.idle_timeout_secs = 2;
            });
            stage.serve_inbox_in_background();
            let mut first = Peer::join(&stage).await;
            first.send(&json!(["REQ", "q", {"kinds": [7]}])).await;
            stage
                .until("queue が埋まる", |stage| {
                    stage.queries.waiting_jobs().count() == 1
                })
                .await;

            let mut peer = Peer::subscribed_to(&stage, 1).await;
            peer.send(&json!(["REQ", "q", {"kinds": [7]}])).await;
            for i in 0..3 {
                peer.expect_pings(1).await;
                let fresh = event(1, 10 + i, 10);
                stage.hand_out(fresh.clone());
                peer.expect_event(&fresh).await;
            }
            for expected in [first.id, peer.id] {
                assert_eq!(stage.next_query().await.conn, expected);
            }
        });
    }

    #[test]
    fn バッファ枠の待機中に切断されても受信済みイベントは破棄しない() {
        run(async {
            let mut stage = stage(|config| {
                config.storage.write_queue_bytes = 1024;
                config.limits.ping_interval_secs = 1;
            });
            stage.serve_inbox_in_background();
            let listener = Peer::subscribed_to(&stage, 20_000).await;
            let mut sender = Peer::join(&stage).await;
            let ephemeral = event(20_000, 2, 10);
            let mut json = Vec::new();
            ephemeral.write_json(&mut json);
            let live = LiveEvent {
                event: ephemeral.clone(),
                body: EventBody::from_json(json.clone(), &MemoryTotal::default()),
            };
            let taken = stage
                .worker
                .shared
                .event_budget
                .try_reserve(live.memory_estimate())
                .unwrap();
            let json: Value = serde_json::from_slice(&json).unwrap();
            sender.send(&json!(["EVENT", json])).await;
            assert_eq!(sender.next_text().await[2], true);
            let sender_id = sender.id;
            drop(sender);
            sleep(Duration::from_secs(4)).await;
            assert!(stage.conn(sender_id).is_some());
            drop(taken);
            let mut listener = listener;
            listener.expect_event(&ephemeral).await;
            stage
                .until(
                    "切断された接続がクリーンアップされる",
                    |stage| stage.conn(sender_id).is_none(),
                )
                .await;
        });
    }

    #[test]
    fn 実行中の_req_は走査範囲数で接続制限枠を消費し_完了後は値数のみになる() {
        run(async {
            let mut stage = stage(|config| {
                config.limits.max_filter_values_per_connection = 10_000;
            });
            stage.serve_inbox_in_background();
            let mut peer = Peer::join(&stage).await;
            for id in ["a", "b", "c"] {
                peer.send(&json!(["REQ", id, pairs(64, 64)])).await;
            }
            let closed = peer.next_text().await;
            assert_eq!((&closed[0], &closed[1]), (&json!("CLOSED"), &json!("c")));
            let reason = closed[2].as_str().unwrap();
            assert!(reason.starts_with("error: ") && reason.contains("pairs"));

            stage.finish_next_query().await;
            assert_eq!(peer.next_text().await, json!(["EOSE", "a"]));
            peer.send(&json!(["REQ", "c", pairs(64, 64)])).await;
            for id in ["b", "c"] {
                stage.finish_next_query().await;
                assert_eq!(peer.next_text().await, json!(["EOSE", id]));
            }
        });
    }

    #[test]
    fn 接続元クォータはワーカー横断で合算し_どの終了経路でも全量返却する() {
        run(async {
            let mut stage = stage(|config| {
                config.limits.max_filter_values_per_connection = 10_000;
                config.limits.max_filter_values_per_ip = 10_000;
            });
            let (writer, queries) = (stage.worker.writer.clone(), stage.worker.queries.clone());
            let shared = Arc::clone(&stage.worker.shared);
            let other_worker = Rc::new(Worker::new(1, shared, writer, queries));
            stage.serve_inbox_in_background();
            let mut watcher = stage.worker.shared.admission.enter().unwrap();
            assert!(watcher.count_against(IpAddr::from([127, 0, 0, 1]).into()));
            let load = watcher.source_load();
            let values = |load: &SourceLoad| load.used().values;

            let mut idle = Peer::join_worker(&other_worker).await;
            idle.send(&json!(["REQ", "s", {"kinds": [1, 2], "limit": 0}]))
                .await;
            assert_eq!(idle.next_text().await[0], "EOSE");
            assert_eq!(values(&load), 2);

            let mut peer = Peer::join(&stage).await;
            peer.send(&json!(["REQ", "a", pairs(64, 64)])).await;
            peer.send(&json!(["COUNT", "b", pairs(64, 64)])).await;
            stage
                .until("実行中の分を数える", |_| {
                    values(&load) == 2 + 2 * 4096
                })
                .await;
            for kind in ["REQ", "COUNT"] {
                idle.send(&json!([kind, "t", pairs(64, 64)])).await;
                let closed = idle.next_text().await;
                assert_eq!((&closed[0], &closed[1]), (&json!("CLOSED"), &json!("t")));
                let reason = closed[2].as_str().unwrap();
                assert!(reason.starts_with("error: ") && reason.contains("your address"));
            }
            assert_eq!(values(&load), 2 + 2 * 4096);

            stage.finish_next_query().await;
            assert_eq!(peer.next_text().await, json!(["EOSE", "a"]));
            assert_eq!(values(&load), 2 + 128 + 4096);
            stage.finish_next_query().await;
            assert_eq!(peer.next_text().await[0], "COUNT");
            assert_eq!(values(&load), 2 + 128);
            peer.send(&json!(["REQ", "a", {"kinds": [1], "limit": 0}]))
                .await;
            assert_eq!(peer.next_text().await[0], "EOSE");
            assert_eq!(values(&load), 2 + 1);
            peer.send(&json!(["CLOSE", "a"])).await;
            stage.until("閉じた分が戻る", |_| values(&load) == 2).await;

            for ending in ["切断", "close", "打ち切り"] {
                let mut leaving = Peer::join(&stage).await;
                let subscription = json!(["REQ", "a", {"kinds": [1, 2, 3], "limit": 0}]);
                leaving.send(&subscription).await;
                leaving.send(&json!(["REQ", "b", pairs(64, 64)])).await;
                leaving.send(&json!(["COUNT", "c", pairs(64, 64)])).await;
                stage
                    .until("実行中の分を数える", |_| {
                        values(&load) == 2 + 3 + 2 * 4096
                    })
                    .await;
                let job = stage.next_query().await;
                let id = leaving.id;
                match ending {
                    "切断" => drop(leaving),
                    "close" => {
                        let mut frame = Vec::new();
                        client::encode_close(&mut frame, None, MASK);
                        leaving.stream.write_all(&frame).await.unwrap();
                    }
                    _ => {
                        let conn = stage.conn(id).unwrap();
                        conn.session.borrow_mut().abandon(&stage.worker);
                        assert_eq!(values(&load), 2);
                        conn.wake();
                    }
                }
                stage.until(ending, |_| values(&load) == 2).await;
                let late = Slice {
                    job,
                    frames: Bytes::new(),
                    end: SliceEnd::Done,
                    completeness: Completeness::Unknown,
                };
                stage.worker.shared.inboxes[0]
                    .try_send(Inbox::Slice(Box::new(late)))
                    .unwrap();
                stage
                    .until("接続がクリーンアップされる", |stage| {
                        stage.conn(id).is_none()
                    })
                    .await;
                assert_eq!(values(&load), 2, "{ending}");
            }
            drop(idle);
            stage
                .until("すべて戻る", |_| load.used() == Load::default())
                .await;
        });
    }

    #[test]
    fn 購読メモリ上限は単一ワーカーに偏っても利用可能で_超過時は別ワーカーでも拒否する() {
        run(async {
            let stage = stage(|config| {
                config.server.workers = 2;
                config.limits.max_subscription_memory_mib = 1;
                config.limits.max_subscription_memory_percent_per_ip = 0;
                config.limits.max_filter_values_per_connection = 100_000;
                config.limits.max_subscriptions = 1000;
                config.limits.req_rate_per_sec = 0;
                config.limits.req_burst = 0;
            });
            stage.keep_subs_tidy_in_background();
            let (writer, queries) = (stage.worker.writer.clone(), stage.worker.queries.clone());
            let shared = Arc::clone(&stage.worker.shared);
            let other_worker = Rc::new(Worker::new(1, shared, writer, queries));
            let mut busy = Peer::join(&stage).await;
            let mut other = Peer::join_worker(&other_worker).await;
            let subscription = |id: usize| {
                let authors: Vec<String> = (0..500)
                    .map(|i| format!("{:064x}", id * 1000 + i))
                    .collect();
                json!(["REQ", id.to_string(), {"authors": authors, "limit": 0}])
            };

            let mut opened = 0;
            loop {
                busy.send(&subscription(opened)).await;
                let reply = busy.next_text().await;
                if reply[0] == "CLOSED" {
                    break;
                }
                assert_eq!(reply[0], "EOSE");
                opened += 1;
            }
            let used_by_one = stage.worker.subs.borrow().memory_usage();
            assert!(used_by_one > 900_000, "{used_by_one}");
            other.send(&subscription(0)).await;
            assert_eq!(other.next_text().await[0], "CLOSED");
            other.send(&json!(["COUNT", "n", {"kinds": [1]}])).await;
            let refused = other.next_text().await;
            assert_eq!(refused[0], "CLOSED");
            assert!(refused[2].as_str().unwrap().starts_with("error: "));

            for id in 0..opened {
                busy.send(&json!(["CLOSE", id.to_string()])).await;
            }
            stage
                .until("メモリが空く", |stage| {
                    let mut subs = stage.worker.subs.borrow_mut();
                    subs.is_empty() && !subs.tidy(0)
                })
                .await;
            other.send(&subscription(0)).await;
            assert_eq!(other.next_text().await[0], "EOSE");
        });
    }

    #[test]
    fn 購読解除後はインデックス格納領域の縮小前でも解放分だけ新規購読を受理する() {
        run(async {
            let stage = stage(|config| {
                config.limits.max_subscription_memory_mib = 1;
                config.limits.max_subscription_memory_percent_per_ip = 0;
                config.limits.max_filter_values_per_connection = 100_000;
                config.limits.max_subscriptions = 1000;
                config.limits.req_rate_per_sec = 0;
                config.limits.req_burst = 0;
            });
            let limit = stage.worker.shared.config.max_subscription_memory();
            let mut peer = Peer::join(&stage).await;
            let subscription = |id: usize| {
                let authors: Vec<String> = (0..500)
                    .map(|i| format!("{:064x}", id * 1000 + i))
                    .collect();
                json!(["REQ", id.to_string(), {"authors": authors, "limit": 0}])
            };

            let mut opened = 0;
            loop {
                peer.send(&subscription(opened)).await;
                let reply = peer.next_text().await;
                if reply[0] == "CLOSED" {
                    break;
                }
                assert_eq!(reply[0], "EOSE");
                opened += 1;
            }
            assert!(opened > 4, "{opened}");
            for id in 0..2 {
                peer.send(&json!(["CLOSE", id.to_string()])).await;
            }
            for id in opened + 1..opened + 3 {
                peer.send(&subscription(id)).await;
                assert_eq!(peer.next_text().await[0], "EOSE");
                assert!(stage.worker.subs.borrow().memory_usage() >= limit);
            }
            peer.send(&subscription(opened + 3)).await;
            assert_eq!(peer.next_text().await[0], "CLOSED");
        });
    }

    #[test]
    fn 多数の値を持つ接続が切断されたら他操作無しでも遅延解放を終えて格納領域を返却する() {
        run(async {
            let stage = stage(|config| {
                config.limits.max_filter_values_per_connection = 100_000;
                config.limits.max_subscriptions = 100;
                config.limits.req_rate_per_sec = 0;
                config.limits.req_burst = 0;
            });
            stage.keep_subs_tidy_in_background();
            let mut peer = Peer::join(&stage).await;
            for id in 0..40 {
                let authors: Vec<String> = (0..1000)
                    .map(|i| format!("{:064x}", id * 10_000 + i))
                    .collect();
                let req = json!(["REQ", id.to_string(), {"authors": authors, "limit": 0}]);
                peer.send(&req).await;
                assert_eq!(peer.next_text().await[0], "EOSE");
            }
            let allocated = stage.worker.subs.borrow().memory_usage();
            let counted = stage.worker.subscription_memory().used();
            assert!(counted > 40_000 * 32, "{counted}");

            drop(peer);
            stage
                .until("インデックスの遅延解放が完了する", |stage| {
                    let mut subs = stage.worker.subs.borrow_mut();
                    subs.is_empty() && !subs.tidy(0)
                })
                .await;

            let left = stage.worker.subs.borrow().memory_usage();
            assert!(left < allocated / 100, "{left} / {allocated}");
            assert_eq!(
                stage.worker.subscription_memory().used(),
                stage.worker.subs.borrow().memory_in_use()
            );
        });
    }

    #[test]
    fn 購読の解除ではクリーンアップを進めず_使用量に計上したまま空き時間に解放する() {
        const SUBS: usize = 200;
        let stage = stage(|_| {});
        let worker = &stage.worker;
        let empty = worker.subs.borrow().memory_in_use();
        let filters_of = |n: usize| {
            let values = (0..100).map(|i| format!("{}", n * 100 + i).into_bytes());
            vec![Filter {
                tags: vec![TagFilter {
                    name: b't',
                    values: values.collect(),
                }],
                ..Filter::default()
            }]
        };
        let key = |slot| SubKey { conn: 0, slot };
        for slot in 0..SUBS {
            worker.subscribe(key(slot), &filters_of(slot));
        }
        let before = worker.subscription_memory().used();
        assert!(before > SUBS * 100 * 32, "{before}");

        for slot in 0..SUBS {
            worker.unsubscribe(key(slot));
        }
        assert!(worker.subs.borrow().is_empty());
        let after = worker.subscription_memory().used();
        assert!(after > before * 9 / 10, "{before} -> {after}");

        let mut turns = 0;
        while worker.tidy_subs_for_a_turn() {
            turns += 1;
        }
        assert!(turns >= SUBS * 100 / TIDY_STEPS_PER_TURN, "{turns}");
        assert_eq!(worker.subscription_memory().used(), empty);
    }

    const EPHEMERAL: u16 = 20_001;

    struct Caller {
        registration: Registration,
        load: SourceLoad,
    }

    impl Caller {
        fn join(stage: &Stage) -> Self {
            let load = SourceLoad::with_limit(Load::UNLIMITED);
            let source = IpAddr::from([127, 0, 0, 1]).into();
            let registration =
                stage
                    .worker
                    .register(source, load.clone(), Quota::unlimited(), None);
            Self { registration, load }
        }

        fn session(&self) -> RefMut<'_, Session> {
            self.registration.conn.session.borrow_mut()
        }

        fn send(&self, stage: &Stage, message: &Value) {
            let mut session = self.session();
            assert!(session.accepts_messages());
            let submission = session.on_text(&stage.worker, &message.to_string());
            assert!(submission.is_none());
        }

        fn is_registering(&self) -> bool {
            !self.session().accepts_messages()
        }

        fn register_some(&self, stage: &Stage) -> bool {
            self.session().register_some(&stage.worker)
        }

        fn finish_registering(&self, stage: &Stage) -> usize {
            let mut turns = 0;
            while self.register_some(stage) {
                turns += 1;
            }
            turns
        }

        fn start_query(&self, stage: &Stage) -> Option<Slice> {
            let limits = SliceLimits {
                budget: usize::MAX,
                bytes: usize::MAX,
                max_effort: u64::MAX,
            };
            let job = self.session().take_job_if_ready()?;
            Some(run_slice(stage.worker.store(), limits, job))
        }

        fn finish_queries(&self, stage: &Stage) {
            while let Some(slice) = self.start_query(stage) {
                self.session().on_slice(&stage.worker, slice);
            }
        }

        fn received(&self) -> Vec<String> {
            let messages = self.received_messages().into_iter();
            let shown = messages.map(|message| match message[0].as_str().unwrap() {
                "EVENT" => message[2]["content"].as_str().unwrap().to_owned(),
                label => label.to_owned(),
            });
            shown.collect()
        }

        fn received_messages(&self) -> Vec<Value> {
            let mut session = self.session();
            let outbox = session.outbox_mut();
            let mut bytes = Vec::new();
            while !outbox.is_empty() {
                let mut slices = [IoSlice::new(&[]); 16];
                let filled = outbox.fill_slices(&mut slices);
                let before = bytes.len();
                for slice in &slices[..filled] {
                    bytes.extend_from_slice(slice);
                }
                outbox.advance(bytes.len() - before);
            }
            let mut decoder = Decoder::new(DecoderConfig {
                role: Role::Client,
                ..DecoderConfig::default()
            });
            let mut input = &mut bytes[..];
            let mut received = Vec::new();
            while let Some(message) = decoder.decode(&mut input).unwrap() {
                let Message::Text(text) = message else {
                    panic!("テキストのはず: {message:?}");
                };
                received.push(serde_json::from_str(text).unwrap());
            }
            received
        }
    }

    impl Stage {
        fn publish(&self, kind: u16, content: &str) {
            let tags = vec![vec!["t".to_owned(), "0".to_owned()]];
            let event = SigningKey::from_seed(1).sign_event(1000, kind, tags, content);
            let mut json = Vec::new();
            event.write_json(&mut json);
            if kind != EPHEMERAL {
                let items = [(&event, &json[..])];
                let written = self.worker.store().write_batch(items, 2000, usize::MAX);
                assert!(written.unwrap().outcomes[0].is_stored());
            }
            let body = EventBody::from_json(json, self.worker.send_memory());
            let live = LiveEvent { event, body };
            self.worker.deliver_one(&live, &mut Vec::new());
        }

        fn finish_tidying(&self) {
            while self.worker.tidy_subs_for_a_turn() {}
        }
    }

    fn many_topics(first: usize, count: usize) -> Value {
        let topics: Vec<String> = (first..first + count).map(|n| n.to_string()).collect();
        json!({ "#t": topics })
    }

    #[test]
    fn 値の多い_req_は分割して登録し_途中でも他の接続に配信する() {
        let stage = stage(|_| {});
        let watcher = Caller::join(&stage);
        watcher.send(&stage, &json!(["REQ", "w", {"kinds": [1], "limit": 0}]));
        assert!(!watcher.is_registering());
        assert_eq!(watcher.received(), ["EOSE"]);

        let caller = Caller::join(&stage);
        caller.send(&stage, &json!(["REQ", "s", many_topics(0, 500)]));
        assert!(!caller.is_registering());
        caller.finish_queries(&stage);
        assert_eq!(caller.received(), ["EOSE"]);

        caller.send(&stage, &json!(["REQ", "l", many_topics(1000, 2000)]));
        let mut turns = 0;
        while caller.is_registering() {
            assert!(caller.register_some(&stage));
            turns += 1;
            let content = turns.to_string();
            stage.publish(1, &content);
            assert_eq!(watcher.received(), [content]);
        }
        assert!(turns >= 2000 / REGISTRATION_STEPS_PER_TURN, "{turns}");
        assert!(turns <= 30, "{turns}");
        assert!(!caller.register_some(&stage));
        assert_eq!(stage.worker.subs.borrow().len(), 3);
    }

    #[test]
    fn 分割登録の途中の数を計測値に出し_接続が終われば引く() {
        let metrics = Metrics::default();
        metrics.recorder().count_on_this_thread();
        let ongoing = || metrics.totals().ongoing_registrations();
        let stage = stage(|_| {});
        for finishes in [true, false] {
            let caller = Caller::join(&stage);
            caller.send(&stage, &json!(["REQ", "s", many_topics(0, 2000)]));
            assert_eq!(ongoing(), 1);
            if finishes {
                caller.finish_registering(&stage);
                assert_eq!(ongoing(), 0);
            }
            drop(caller);
            assert_eq!(ongoing(), 0);
        }
    }

    #[test]
    fn 分割登録の途中とクエリの開始後に保存されたイベントは_eose_の前か後に一度だけ届く() {
        let request = json!(["REQ", "s", many_topics(0, 2000)]);
        let turns = {
            let stage = stage(|_| {});
            let caller = Caller::join(&stage);
            caller.send(&stage, &request);
            caller.finish_registering(&stage)
        };
        assert!(turns > 2, "{turns}");
        for turns_before in 0..turns {
            let stage = stage(|_| {});
            let caller = Caller::join(&stage);
            caller.send(&stage, &request);
            for _ in 0..turns_before {
                assert!(caller.register_some(&stage));
            }
            assert!(caller.is_registering());
            stage.publish(1, "while registering");
            caller.finish_registering(&stage);
            let slice = caller.start_query(&stage).unwrap();
            stage.publish(1, "while querying");
            assert_eq!(caller.received(), [""; 0]);
            caller.session().on_slice(&stage.worker, slice);
            caller.finish_queries(&stage);
            stage.publish(1, "after eose");
            assert_eq!(
                caller.received(),
                ["while registering", "EOSE", "while querying", "after eose"],
                "{turns_before}"
            );
        }
    }

    #[test]
    fn 値の多い_req_への置き換え中は_保存しないイベントを前の購読で一度ずつ配信する() {
        let stage = stage(|_| {});
        let caller = Caller::join(&stage);
        caller.send(
            &stage,
            &json!(["REQ", "s", {"kinds": [EPHEMERAL], "limit": 0}]),
        );
        assert_eq!(caller.received(), ["EOSE"]);
        caller.send(&stage, &json!(["REQ", "s", many_topics(0, 2000)]));
        let mut turns = 0;
        while caller.is_registering() {
            stage.publish(EPHEMERAL, &turns.to_string());
            assert_eq!(caller.received(), [turns.to_string()]);
            caller.register_some(&stage);
            turns += 1;
        }
        assert!(turns > 2, "{turns}");
        assert_eq!(stage.worker.subs.borrow().len(), 1);
        stage.publish(EPHEMERAL, "held");
        caller.finish_queries(&stage);
        assert_eq!(caller.received(), ["EOSE", "held"]);
        assert_eq!(caller.load.used().values, 2000);
    }

    #[test]
    fn 置き換え中に前の購読を打ち切っても_新しい購読の_closed_と誤解される応答は送らない() {
        let stage = stage(|_| {});
        let held_at_most = stage.worker.shared.limits.send_buffer_bytes / 2;
        let caller = Caller::join(&stage);
        caller.send(&stage, &json!(["REQ", "s", {"kinds": [EPHEMERAL]}]));
        caller.send(&stage, &json!(["REQ", "s", many_topics(0, 2000)]));
        for _ in 0..=held_at_most / LARGE {
            stage.publish(EPHEMERAL, &"x".repeat(LARGE));
        }
        assert!(stage.worker.subs.borrow().is_empty());
        assert!(caller.is_registering());
        caller.finish_registering(&stage);
        caller.finish_queries(&stage);
        assert_eq!(caller.received(), ["EOSE"]);
        assert_eq!(caller.load.used().values, 2000);
    }

    #[test]
    fn 値の多い_req_への置き換えは前の購読の分を除いて上限を判定し_拒否したら前の購読も終える() {
        let stage = stage(|config| {
            config.limits.max_subscriptions = 2;
            config.limits.max_filter_values_per_request = 3000;
            config.limits.max_filter_values_per_connection = 3000;
        });
        let caller = Caller::join(&stage);
        for (id, first, count) in [("a", 0, 1000), ("s", 1000, 1500), ("s", 3000, 1800)] {
            caller.send(&stage, &json!(["REQ", id, many_topics(first, count)]));
            assert!(caller.is_registering(), "{id} {count}");
            caller.finish_registering(&stage);
            caller.finish_queries(&stage);
            assert_eq!(caller.received(), ["EOSE"], "{id} {count}");
        }
        assert_eq!(caller.load.used().values, 2800);
        assert_eq!(stage.worker.subs.borrow().len(), 2);

        caller.send(&stage, &json!(["REQ", "b", many_topics(0, 600)]));
        assert_eq!(caller.received(), ["CLOSED"]);
        assert_eq!(caller.load.used().values, 2800);

        caller.send(
            &stage,
            &json!(["REQ", "s", many_topics(0, 2000), many_topics(0, 1)]),
        );
        assert!(!caller.is_registering());
        assert_eq!(caller.received(), ["CLOSED"]);
        assert_eq!(caller.load.used().values, 1000);
        assert_eq!(stage.worker.subs.borrow().len(), 1);
    }

    #[test]
    fn レート制限を超えた_req_ではインデックスを整理せず_前の購読を終えて_closed_を返す() {
        const VALUES_OF_REPLACED: usize = 100;
        let stage = stage(|config| {
            config.limits.max_subscription_memory_mib = 1;
            config.limits.req_rate_per_sec = 1;
            config.limits.req_burst = 1;
        });
        let worker = &stage.worker;
        let caller = Caller::join(&stage);
        let few = json!(["REQ", "s", many_topics(0, VALUES_OF_REPLACED)]);
        caller.send(&stage, &few);
        caller.finish_queries(&stage);
        assert_eq!(caller.received(), ["EOSE"]);
        let ended = SubKey {
            conn: caller.registration.conn.client.conn,
            slot: 99,
        };
        let topics = (0..40_000).map(|n| format!("{n}").into_bytes()).collect();
        let topics = TagFilter {
            name: b't',
            values: topics,
        };
        worker.subscribe(
            ended,
            &[Filter {
                tags: vec![topics],
                ..Filter::default()
            }],
        );
        worker.unsubscribe(ended);
        let before = worker.subscription_memory().used();
        assert!(before > worker.shared.config.max_subscription_memory());

        let unsupported = json!(["COUNT", "uses up the burst", {"search": "x"}]);
        let limited = json!(["REQ", "s", many_topics(0, 2000)]);
        for message in [unsupported, limited] {
            caller.send(&stage, &message);
        }
        assert_eq!(caller.received(), ["CLOSED", "CLOSED"]);
        assert!(worker.subs.borrow().is_empty());
        assert_eq!(caller.load.used(), Load::default());
        let freed = before.saturating_sub(worker.subscription_memory().used());
        assert!(freed <= VALUES_OF_REPLACED * 160, "{freed}");
    }

    #[test]
    fn 分割登録の途中で接続が終わっても_購読も負荷もメモリも残さない() {
        let stage = stage(|_| {});
        let worker = &stage.worker;
        let empty = worker.subs.borrow().memory_in_use();
        for ending in ["close", "打ち切り", "切断"] {
            for is_replacing in [false, true] {
                for turns_before in [0, 1, 4] {
                    let caller = Caller::join(&stage);
                    if is_replacing {
                        caller.send(&stage, &json!(["REQ", "s", many_topics(0, 100)]));
                    }
                    caller.send(&stage, &json!(["REQ", "s", many_topics(0, 2000)]));
                    for _ in 0..turns_before {
                        assert!(caller.register_some(&stage));
                    }
                    assert!(caller.is_registering());
                    assert_eq!(caller.load.used().values, 2000);
                    assert!(worker.subscription_memory().used() > empty + 2000 * 32);

                    let load = caller.load.clone();
                    match ending {
                        "close" => caller.session().begin_close(worker, None, ""),
                        "打ち切り" => caller.session().abandon(worker),
                        _ => drop(caller),
                    }
                    let case = format!("{ending} {is_replacing} {turns_before}");
                    assert_eq!(load.used(), Load::default(), "{case}");
                    assert!(worker.subs.borrow().is_empty(), "{case}");
                    stage.finish_tidying();
                    assert_eq!(worker.subscription_memory().used(), empty, "{case}");
                }
            }
        }
    }

    #[test]
    fn 値の多い_req_は登録が終わる前から購読メモリに計上し_上限を超えたら拒否する() {
        let stage = stage(|config| config.limits.max_subscription_memory_mib = 1);
        let limit = stage.worker.shared.config.max_subscription_memory();
        let memory = stage.worker.subscription_memory();
        let empty = stage.worker.subs.borrow().memory_in_use();
        let mut callers = Vec::new();
        loop {
            let caller = Caller::join(&stage);
            caller.send(&stage, &json!(["REQ", "s", many_topics(0, 2000)]));
            if !caller.is_registering() {
                assert_eq!(caller.received(), ["CLOSED"]);
                break;
            }
            callers.push(caller);
            assert!(callers.len() <= 4, "{}", memory.used());
        }
        assert!(!callers.is_empty());
        assert!(memory.used() >= limit);
        for caller in &callers {
            caller.finish_registering(&stage);
            caller.finish_queries(&stage);
            assert_eq!(caller.received(), ["EOSE"]);
        }
        assert!(memory.used() < limit);
        drop(callers);
        stage.finish_tidying();
        assert_eq!(memory.used(), empty);
    }

    #[test]
    fn 値の多い_req_に続けて届いたメッセージは_登録が終わってから届いた順に処理する() {
        run(async {
            let stage = stage(|_| {});
            stage.keep_subs_tidy_in_background();
            let mut peer = Peer::join(&stage).await;
            let mut many = many_topics(0, 2000);
            many["limit"] = json!(0);
            let few = json!({"kinds": [1], "limit": 0});
            for message in [
                json!(["REQ", "s", many]),
                json!(["CLOSE", "s"]),
                json!(["REQ", "t", many]),
                json!(["REQ", "t", many]),
                json!(["REQ", "t", few]),
                json!(["REQ", "u", few]),
                json!(["REQ", "u", many]),
            ] {
                peer.send(&message).await;
            }
            for id in ["s", "t", "t", "t", "u", "u"] {
                assert_eq!(peer.next_text().await, json!(["EOSE", id]));
            }
            let subs = stage.worker.subs.borrow();
            assert_eq!(subs.len(), 2);
            let key = |slot| SubKey {
                conn: peer.id,
                slot,
            };
            let mut values: Vec<_> = (0..4).filter_map(|n| subs.values_of(&key(n))).collect();
            values.sort_unstable();
            assert_eq!(values, [1, 2000]);
        });
    }

    #[test]
    fn 待機中の_count_も購読メモリに計上し_上限超過時は拒否し_完了後に返却する() {
        run(async {
            let mut stage = stage(|config| {
                config.limits.max_subscription_memory_mib = 1;
                config.limits.max_subscription_memory_percent_per_ip = 0;
                config.limits.max_filter_values_per_connection = 1_000_000;
            });
            stage.serve_inbox_in_background();
            let mut peer = Peer::join(&stage).await;
            let before = stage.worker.subscription_memory().used();
            for id in 0..10 {
                peer.send(&json!(["COUNT", id.to_string(), pairs(64, 64)]))
                    .await;
            }
            let first_refused = peer.next_text().await;
            assert_eq!(first_refused[0], "CLOSED");
            let accepted: usize = first_refused[1].as_str().unwrap().parse().unwrap();
            assert!((4..8).contains(&accepted), "{accepted}");
            for _ in accepted + 1..10 {
                assert_eq!(peer.next_text().await[0], "CLOSED");
            }
            for id in 0..accepted {
                stage.finish_next_query().await;
                assert_eq!(
                    peer.next_text().await,
                    json!(["COUNT", id.to_string(), {"count": 0}])
                );
            }
            assert_eq!(stage.worker.subscription_memory().used(), before);
            peer.send(&json!(["COUNT", "again", pairs(64, 64)])).await;
            stage.finish_next_query().await;
            assert_eq!(peer.next_text().await[0], "COUNT");
        });
    }

    #[test]
    fn 更新した国のデータベースは_新しい接続から効き_開いている接続はそのまま残す() {
        let dir = temporary_dir();
        let path = dir.path().join("country.mmdb");
        let loopback_in =
            |code: &str| country_database(&[("127.0.0.0", 8, code), ("192.0.2.0", 24, "JP")]);
        std::fs::write(&path, loopback_in("JP")).unwrap();
        let stage = stage(|config| {
            config.access.allowed_countries = vec![country("JP")];
            config.access.geoip_database = path.clone();
        });
        run(async {
            let mut staying = Peer::subscribed_to(&stage, 1).await;
            let elsewhere = loopback_in("US");
            std::fs::write(&path, [elsewhere.as_slice(), &[0]].concat()).unwrap();
            let countries = stage.worker.shared.rules.countries.as_ref().unwrap();
            let database = countries.database().unwrap();
            assert!(database.load_again_if_updated().unwrap());

            let (_, mut refused, head) = Peer::knock(&stage.worker).await;
            assert!(head.starts_with(b"HTTP/1.1 403 "));
            assert_eq!(refused.read(&mut [0]).await.unwrap(), 0);
            staying
                .send(&json!(["REQ", "t", {"kinds": [1], "limit": 0}]))
                .await;
            assert_eq!(staying.next().await, Seen::Text(json!(["EOSE", "t"])));

            std::fs::write(&path, loopback_in("JP")).unwrap();
            assert!(database.load_again_if_updated().unwrap());
            Peer::join(&stage).await;
        });
    }

    #[test]
    fn 読めないイベントは_eose_までの保留にも加えない() {
        const RECIPIENT: u64 = 2;
        run(async {
            let mut stage = stage(|config| {
                config.nips.nip42 = true;
                config.nips.nip59 = true;
                config.server.public_url =
                    Some(PublicUrl::try_from(PUBLIC_URL.to_owned()).unwrap());
            });
            stage.serve_inbox_in_background();
            let mut anonymous = Peer::join(&stage).await;
            assert_eq!(anonymous.next_text().await[0], "AUTH");
            let mut recipient = Peer::join(&stage).await;
            recipient.authenticate(RECIPIENT).await;
            let mut other = Peer::join(&stage).await;
            other.authenticate(RECIPIENT + 1).await;

            let address = hex::encode(&SigningKey::from_seed(RECIPIENT).pubkey());
            let to_recipient = vec![vec!["p".to_owned(), address.clone()]];
            let wrap = |created_at, kind| {
                SigningKey::from_seed(9).sign_event(created_at, kind, to_recipient.clone(), "")
            };
            let held = [wrap(1, 1059), wrap(2, 21059), wrap(3, 1)];
            for (peer, can_read) in [
                (&mut anonymous, false),
                (&mut recipient, true),
                (&mut other, false),
            ] {
                let eose = match can_read {
                    true => json!(["EOSE", "s"]),
                    false => json!(["EOSE", "s", ["auth"]]),
                };
                peer.send(&json!(["REQ", "s", {"#p": [address]}])).await;
                let query = stage.next_query().await;
                for event in &held {
                    stage.hand_out(event.clone());
                }
                stage.finish_query(query);
                assert_eq!(peer.next_text().await, eose);
                let after_eose = wrap(4, 1059);
                stage.hand_out(after_eose.clone());
                let last = wrap(5, 1);
                stage.hand_out(last.clone());
                let received = held.iter().chain([&after_eose, &last]);
                for event in received.filter(|event| can_read || event.kind == 1) {
                    peer.expect_event(event).await;
                }
                peer.send(&json!(["CLOSE", "s"])).await;
            }
        });
    }

    fn one_slice_of(stage: &Stage, job: QueryJob) -> Slice {
        let limits = SliceLimits {
            budget: usize::MAX,
            bytes: usize::MAX,
            max_effort: u64::MAX,
        };
        run_slice(stage.worker.store(), limits, job)
    }

    fn return_slice(stage: &Stage, slice: Slice) {
        stage.worker.shared.inboxes[0]
            .try_send(Inbox::Slice(Box::new(slice)))
            .unwrap();
    }

    const OPEN_A_SYNC: [&str; 2] = ["NEG-OPEN", "s"];
    const EMPTY_SET: &str = "6100000200";

    #[test]
    fn 接続を閉じ始めた時点で_閉じ終わる前でも同期のメモリを戻す() {
        run(async {
            let stage = stage(|config| config.nips.nip77 = true);
            let used = || stage.worker.shared.syncs.memory.used();
            let endings: [fn(&mut Session, &Worker); 2] = [
                |session, worker| session.begin_close(worker, None, ""),
                Session::abandon,
            ];
            for end in endings {
                let caller = Caller::join(&stage);
                for id in ["open", "waiting"] {
                    caller.finish_queries(&stage);
                    caller.send(&stage, &json!(["NEG-OPEN", id, {}, EMPTY_SET]));
                }
                assert!(used() > 2048, "{}", used());
                end(&mut caller.session(), &stage.worker);
                assert_eq!(used(), 0);
            }
        });
    }

    #[test]
    fn 同期のメモリは_切断すると戻り_処理中の分はスライスが戻った時点で戻る() {
        run(async {
            let mut stage = stage(|config| config.nips.nip77 = true);
            stage.serve_inbox_in_background();
            let mut peer = Peer::join(&stage).await;
            let [label, id] = OPEN_A_SYNC;
            for id in [id, "second"] {
                peer.send(&json!([label, id, {}, EMPTY_SET])).await;
            }
            let used = |stage: &Stage| stage.worker.shared.syncs.memory.used();
            let job = stage.next_query().await;
            stage
                .until("2 件目も計上する", |stage| used(stage) >= 2 * 2048)
                .await;
            let of_both = used(&stage);
            let gone = peer.id;
            drop(peer);
            stage
                .until("切断を検出する", |stage| stage.conn(gone).is_none())
                .await;
            assert_eq!(used(&stage), of_both / 2);
            return_slice(&stage, one_slice_of(&stage, job));
            stage.until("すべて戻る", |stage| used(stage) == 0).await;
        });
    }

    #[test]
    fn 応答を待たない_neg_msg_は同期を閉じ_処理中だった応答は開き直した同期に混ざらない() {
        run(async {
            let mut stage = stage(|config| config.nips.nip77 = true);
            stage.serve_inbox_in_background();
            let mut peer = Peer::join(&stage).await;
            let [label, id] = OPEN_A_SYNC;
            let open = json!([label, id, {}, EMPTY_SET]);
            peer.send(&open).await;
            let first = stage.next_query().await;
            peer.send(&json!(["NEG-MSG", id, EMPTY_SET])).await;
            let refused = peer.next_text().await;
            assert_eq!((&refused[0], &refused[1]), (&json!("NEG-ERR"), &json!(id)));
            assert!(refused[2].as_str().unwrap().starts_with("invalid: "));

            peer.send(&open).await;
            peer.send(&json!(["REQ", "r", {"limit": 0}])).await;
            assert_eq!(peer.next_text().await, json!(["EOSE", "r"]));
            let mut stale = one_slice_of(&stage, first);
            while stale.end == SliceEnd::More {
                stale = one_slice_of(&stage, stale.job);
            }
            assert!(!stale.frames.is_empty());
            return_slice(&stage, stale);

            let second = stage.next_query().await;
            peer.send(&json!(["REQ", "r", {"limit": 0}])).await;
            assert_eq!(peer.next_text().await, json!(["EOSE", "r"]));
            return_slice(&stage, one_slice_of(&stage, second));
            let second = stage.next_query().await;
            return_slice(&stage, one_slice_of(&stage, second));
            assert_eq!(peer.next_text().await, json!(["NEG-MSG", id, "61"]));
        });
    }

    #[derive(Debug, Clone)]
    enum Step {
        Req { conn: usize, id: u8, topics: usize },
        Count { conn: usize, topics: usize },
        Close { conn: usize, id: u8 },
        NegOpen { conn: usize, id: u8, topics: usize },
        NegMsg { conn: usize, id: u8 },
        NegClose { conn: usize, id: u8 },
        Register { conn: usize },
        TakeQuery { conn: usize },
        ReturnSlice { conn: usize },
        Publish,
        Reconnect { conn: usize },
        Settle,
    }

    const CALLERS: usize = 3;

    fn steps() -> impl Strategy<Value = Vec<Step>> {
        let conn = || 0..CALLERS;
        let id = || 0..3_u8;
        let topics = || prop::sample::select(vec![1, 5, 300, 900, 1500]);
        let step = prop_oneof![
            5 => (conn(), id(), topics()).prop_map(|(conn, id, topics)| Step::Req { conn, id, topics }),
            2 => (conn(), topics()).prop_map(|(conn, topics)| Step::Count { conn, topics }),
            2 => (conn(), id()).prop_map(|(conn, id)| Step::Close { conn, id }),
            3 => (conn(), id(), topics()).prop_map(|(conn, id, topics)| Step::NegOpen { conn, id, topics }),
            2 => (conn(), id()).prop_map(|(conn, id)| Step::NegMsg { conn, id }),
            1 => (conn(), id()).prop_map(|(conn, id)| Step::NegClose { conn, id }),
            6 => conn().prop_map(|conn| Step::Register { conn }),
            5 => conn().prop_map(|conn| Step::TakeQuery { conn }),
            5 => conn().prop_map(|conn| Step::ReturnSlice { conn }),
            2 => Just(Step::Publish),
            1 => conn().prop_map(|conn| Step::Reconnect { conn }),
            2 => Just(Step::Settle),
        ];
        prop::collection::vec(step, 1..60)
    }

    struct Tracked {
        caller: Caller,
        open: HashMap<String, usize>,
        in_flight: Option<Slice>,
    }

    impl Tracked {
        fn join(stage: &Stage, load: &SourceLoad) -> Self {
            let source = IpAddr::from([127, 0, 0, 1]).into();
            let registration =
                stage
                    .worker
                    .register(source, load.clone(), Quota::unlimited(), None);
            let load = load.clone();
            Self {
                caller: Caller { registration, load },
                open: HashMap::new(),
                in_flight: None,
            }
        }

        fn read(&mut self) {
            for message in self.caller.received_messages() {
                if message[0] == "CLOSED" {
                    self.open.remove(message[1].as_str().unwrap());
                }
            }
        }

        fn say(&mut self, stage: &Stage, message: &Value) -> bool {
            self.read();
            if !self.caller.session().accepts_messages() {
                return false;
            }
            self.caller.send(stage, message);
            true
        }

        fn take_query(&mut self, stage: &Stage) {
            if self.in_flight.is_none() {
                self.in_flight = self.caller.start_query(stage);
            }
        }

        fn return_slice(&mut self, stage: &Stage) {
            if let Some(slice) = self.in_flight.take() {
                self.caller.session().on_slice(&stage.worker, slice);
            }
            self.read();
        }

        fn finish_work(&mut self, stage: &Stage) {
            self.caller.finish_registering(stage);
            loop {
                self.return_slice(stage);
                self.take_query(stage);
                if self.in_flight.is_none() {
                    break;
                }
            }
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            failure_persistence: None,
            ..ProptestConfig::with_cases(64)
        })]

        #[test]
        fn 要求と切断の順序によらず_接続元の負荷は開いている購読の分に一致し_終えれば_0_に戻る(
            steps in steps(),
        ) {
            let stage = stage(|config| {
                config.nips.nip45 = true;
                config.nips.nip77 = true;
            });
            let empty = stage.worker.subs.borrow().memory_in_use();
            let max = Load { values: 4000, bytes: 1 << 20 };
            let load = SourceLoad::with_limit(max);
            let mut callers: Vec<Tracked> =
                (0..CALLERS).map(|_| Tracked::join(&stage, &load)).collect();
            for step in steps.into_iter().chain([Step::Settle]) {
                match step {
                    Step::Req { conn, id, topics } => {
                        let id = format!("s{id}");
                        let req = json!(["REQ", id, many_topics(0, topics)]);
                        if callers[conn].say(&stage, &req) {
                            callers[conn].open.insert(id, topics);
                            callers[conn].read();
                        }
                    }
                    Step::Count { conn, topics } => {
                        callers[conn].say(&stage, &json!(["COUNT", "c", many_topics(0, topics)]));
                    }
                    Step::Close { conn, id } => {
                        let id = format!("s{id}");
                        if callers[conn].say(&stage, &json!(["CLOSE", id])) {
                            callers[conn].open.remove(&id);
                        }
                    }
                    Step::NegOpen { conn, id, topics } => {
                        let filter = many_topics(0, topics);
                        let open = json!(["NEG-OPEN", format!("n{id}"), filter, EMPTY_SET]);
                        callers[conn].say(&stage, &open);
                    }
                    Step::NegMsg { conn, id } => {
                        let message = json!(["NEG-MSG", format!("n{id}"), EMPTY_SET]);
                        callers[conn].say(&stage, &message);
                    }
                    Step::NegClose { conn, id } => {
                        callers[conn].say(&stage, &json!(["NEG-CLOSE", format!("n{id}")]));
                    }
                    Step::Register { conn } => {
                        callers[conn].caller.register_some(&stage);
                        callers[conn].read();
                    }
                    Step::TakeQuery { conn } => callers[conn].take_query(&stage),
                    Step::ReturnSlice { conn } => callers[conn].return_slice(&stage),
                    Step::Publish => stage.publish(EPHEMERAL, "x"),
                    Step::Reconnect { conn } => {
                        callers[conn] = Tracked::join(&stage, &load);
                    }
                    Step::Settle => {
                        for tracked in &mut callers {
                            tracked.finish_work(&stage);
                            for id in 0..3 {
                                let close = json!(["NEG-CLOSE", format!("n{id}")]);
                                prop_assert!(tracked.say(&stage, &close));
                            }
                        }
                        let open = callers.iter().flat_map(|tracked| tracked.open.values());
                        prop_assert_eq!(load.used().values, open.sum::<usize>());
                        prop_assert_eq!(stage.worker.shared.syncs.memory.used(), 0);
                    }
                }
                prop_assert!(load.used().values <= max.values && load.used().bytes <= max.bytes);
            }
            for tracked in &mut callers {
                for id in 0..3 {
                    let close = json!(["CLOSE", format!("s{id}")]);
                    prop_assert!(tracked.say(&stage, &close));
                }
            }
            prop_assert_eq!(load.used(), Load::default());
            prop_assert!(stage.worker.subs.borrow().is_empty());
            stage.finish_tidying();
            prop_assert!(stage.worker.subscription_memory().used() <= empty);
        }
    }
}
