use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::task::Waker;
use std::time::Duration;

use sabotenic_proto::{Filter, MessageLimits};
use sabotenic_store::Store;
use sabotenic_subs::SubIndex;
use tokio::sync::{Notify, OwnedSemaphorePermit, mpsc};
use tokio::task::{spawn_local, yield_now};
use tokio::time::sleep;

use crate::admission::Admission;
use crate::config::{Config, Limits};
use crate::flow::{ConnId, Delivery, EventBudget, Inbox, IncomingEvent, LiveEvent, WorkerIndex};
use crate::handshake::HandshakeRules;
use crate::listen::ConnectionSource;
use crate::query::QueryJob;
use crate::session::{Session, Submission};

const READ_BUFFER_BYTES: usize = 64 * 1024;
const INBOX_MESSAGES_PER_TURN: usize = 64;
const EVENTS_DELIVERED_PER_TURN: usize = 16;
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

#[derive(Debug)]
pub struct Shared {
    pub config: Config,
    pub limits: Arc<Limits>,
    pub message_limits: MessageLimits,
    pub rules: HandshakeRules,
    pub store: Store,
    pub admission: Arc<Admission>,
    pub event_budget: EventBudget,
    pub index_bytes_per_worker: usize,
    pub inboxes: Vec<mpsc::Sender<Inbox>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SubKey {
    pub conn: ConnId,
    pub slot: usize,
}

pub struct Conn {
    pub id: ConnId,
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
    pub writer: std::sync::mpsc::Sender<IncomingEvent>,
    pub queries: mpsc::Sender<QueryJob>,
}

pub struct Worker {
    index: WorkerIndex,
    shared: Arc<Shared>,
    writer: std::sync::mpsc::Sender<IncomingEvent>,
    queries: mpsc::Sender<QueryJob>,
    read_buffer: RefCell<Box<[u8]>>,
    conns: RefCell<HashMap<ConnId, Rc<Conn>>>,
    subs: RefCell<SubIndex<SubKey>>,
    next_conn: Cell<ConnId>,
    is_stopping: Cell<bool>,
    last_conn_left: Notify,
}

pub struct UndeliveredBroadcast {
    delivery: Arc<Delivery>,
    full_inboxes: Vec<WorkerIndex>,
}

pub enum Blocked {
    OnBudget(Box<Submission>),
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
    let worker = Rc::new(Worker {
        index,
        shared,
        writer,
        queries,
        read_buffer: RefCell::new(vec![0; READ_BUFFER_BYTES].into_boxed_slice()),
        conns: RefCell::new(HashMap::new()),
        subs: RefCell::new(SubIndex::new()),
        next_conn: Cell::new(0),
        is_stopping: Cell::new(false),
        last_conn_left: Notify::new(),
    });
    let accepting = spawn_local(source.run(Rc::clone(&worker)));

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
            tracing::warn!(left, "閉じ終わらない接続を切った");
        }
    }
}

impl Worker {
    pub fn index(&self) -> WorkerIndex {
        self.index
    }

    pub fn shared(&self) -> &Shared {
        &self.shared
    }

    pub fn store(&self) -> &Store {
        &self.shared.store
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

    pub fn subscribe(&self, key: SubKey, filters: &[Filter]) -> usize {
        self.subs.borrow_mut().insert(key, filters).values
    }

    pub fn has_room_for_subscriptions(&self) -> bool {
        self.subs.borrow().memory_usage() < self.shared.index_bytes_per_worker
    }

    pub fn unsubscribe(&self, key: SubKey) -> usize {
        self.subs.borrow_mut().remove(&key).unwrap_or(0)
    }

    pub fn register(self: &Rc<Self>) -> Registration {
        let id = self.next_conn.get();
        self.next_conn.set(id + 1);
        let session = Session::new(
            id,
            Arc::clone(&self.shared.limits),
            self.shared.config.storage.query_slice_bytes,
        );
        let conn = Rc::new(Conn {
            id,
            session: RefCell::new(session),
            waker: Cell::new(None),
        });
        self.conns.borrow_mut().insert(id, Rc::clone(&conn));
        Registration {
            worker: Rc::clone(self),
            conn,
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
        }
        true
    }

    async fn on_inbox(&self, message: Inbox) {
        match message {
            Inbox::Written { receipts, delivery } => {
                for receipt in &receipts {
                    if let Some(conn) = self.find(receipt.conn) {
                        conn.session.borrow_mut().on_receipt(receipt);
                        conn.wake();
                    }
                }
                if let Some(delivery) = delivery {
                    self.deliver(&delivery).await;
                }
            }
            Inbox::Deliver(delivery) => self.deliver(&delivery).await,
            Inbox::Slice(slice) => {
                if let Some(conn) = self.find(slice.job.conn) {
                    conn.session.borrow_mut().on_slice(self, *slice);
                    conn.wake();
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
        for (turn, events) in delivery
            .events
            .chunks(EVENTS_DELIVERED_PER_TURN)
            .enumerate()
        {
            if turn > 0 {
                yield_now().await;
            }
            for live in events {
                matched.clear();
                self.subs
                    .borrow_mut()
                    .find_matches(&live.event, &mut matched);
                let conns = self.conns.borrow();
                for key in &matched {
                    if let Some(conn) = conns.get(&key.conn) {
                        conn.session
                            .borrow_mut()
                            .deliver(self, key.slot, &live.body);
                        conn.wake();
                    }
                }
            }
        }
    }

    pub fn try_submit(&self, conn: ConnId, submission: Submission) -> Result<(), Blocked> {
        let (Submission::Write(live) | Submission::Broadcast(live)) = &submission;
        match self.shared.event_budget.try_reserve(live) {
            Some(budget) => self.launch(conn, submission, budget),
            None => Err(Blocked::OnBudget(Box::new(submission))),
        }
    }

    pub async fn submit_blocked(&self, conn: ConnId, blocked: Blocked) {
        let undelivered = match blocked {
            Blocked::OnInboxes(undelivered) => undelivered,
            Blocked::OnBudget(submission) => {
                let (Submission::Write(live) | Submission::Broadcast(live)) = &*submission;
                let Some(budget) = self.shared.event_budget.reserve(live).await else {
                    return;
                };
                match self.launch(conn, *submission, budget) {
                    Err(Blocked::OnInboxes(undelivered)) => undelivered,
                    Ok(()) | Err(Blocked::OnBudget(_)) => return,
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
        conn: ConnId,
        submission: Submission,
        budget: OwnedSemaphorePermit,
    ) -> Result<(), Blocked> {
        match submission {
            Submission::Write(live) => {
                let incoming = IncomingEvent {
                    worker: self.index,
                    conn,
                    live,
                    budget,
                };
                if self.writer.send(incoming).is_err() {
                    tracing::error!("ライターが止まっているので、イベントを保存できない");
                }
                Ok(())
            }
            Submission::Broadcast(live) => self.broadcast(live, budget),
        }
    }

    fn broadcast(&self, live: LiveEvent, budget: OwnedSemaphorePermit) -> Result<(), Blocked> {
        let delivery = Delivery::new(vec![live], budget);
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
        match self.queries.try_send(job) {
            Ok(()) => None,
            Err(mpsc::error::TrySendError::Full(job) | mpsc::error::TrySendError::Closed(job)) => {
                Some(job)
            }
        }
    }

    pub async fn query_when_free(&self, job: QueryJob) {
        if self.queries.send(job).await.is_err() {
            tracing::error!("問い合わせスレッドが止まっている");
        }
    }
}

pub struct Registration {
    worker: Rc<Worker>,
    pub conn: Rc<Conn>,
}

impl Registration {
    pub fn end_subscriptions(&self) {
        self.conn.session.borrow_mut().end_everything(&self.worker);
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.end_subscriptions();
        let mut conns = self.worker.conns.borrow_mut();
        conns.remove(&self.conn.id);
        if conns.is_empty() {
            self.worker.last_conn_left.notify_one();
        }
    }
}
