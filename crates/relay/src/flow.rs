use std::sync::Arc;

use bytes::Bytes;
use sabotenic_proto::{Event, Id, RelayMessage};
use sabotenic_store::{WriteItem, WriteOutcome};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::client_address::Source;
use crate::erasure::EraseOrder;
use crate::groups::GroupRefusal;
use crate::membership::MembershipAnswer;
use crate::memory::{MemoryShare, MemoryTotal};
use crate::query::Slice;
use crate::quota::StorageCharge;
use crate::refused_events::EventRefusal;

const EVENT_OVERHEAD_BYTES: usize = 512;
const TAG_ELEMENT_OVERHEAD_BYTES: usize = 64;

pub type WorkerIndex = usize;
pub type ConnId = u64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Client {
    pub worker: WorkerIndex,
    pub conn: ConnId,
    pub source: Source,
}

#[derive(Debug)]
struct CountedJson {
    json: Vec<u8>,
    _counted_until_the_last_holder_is_done: MemoryShare,
}

impl AsRef<[u8]> for CountedJson {
    fn as_ref(&self) -> &[u8] {
        &self.json
    }
}

#[derive(Debug, Clone)]
pub struct EventBody(Bytes);

impl EventBody {
    pub fn from_json(mut json: Vec<u8>, send_memory: &MemoryTotal) -> Self {
        json.extend_from_slice(RelayMessage::EVENT_SUFFIX);
        json.shrink_to_fit();
        Self(Bytes::from_owner(CountedJson {
            _counted_until_the_last_holder_is_done: send_memory.share_of(json.capacity()),
            json,
        }))
    }

    pub fn json(&self) -> &[u8] {
        self.0
            .strip_suffix(RelayMessage::EVENT_SUFFIX)
            .unwrap_or_default()
    }

    pub fn end_of_message(&self) -> &Bytes {
        &self.0
    }
}

#[derive(Debug)]
pub struct LiveEvent {
    pub event: Event,
    pub body: EventBody,
}

impl LiveEvent {
    pub fn memory_estimate(&self) -> usize {
        let elements: usize = self.event.tags.iter().map(|tag| tag.len() + 1).sum();
        EVENT_OVERHEAD_BYTES
            + self.body.0.len()
            + self.event.content.len()
            + elements * TAG_ELEMENT_OVERHEAD_BYTES
    }
}

#[derive(Debug, Clone)]
pub struct EventBudget {
    semaphore: Arc<Semaphore>,
    capacity: u32,
}

impl EventBudget {
    pub fn new(bytes: usize) -> Self {
        let capacity = u32::try_from(bytes).unwrap_or(u32::MAX);
        Self {
            semaphore: Arc::new(Semaphore::new(capacity as usize)),
            capacity,
        }
    }

    pub fn try_reserve(&self, bytes: usize) -> Option<OwnedSemaphorePermit> {
        Arc::clone(&self.semaphore)
            .try_acquire_many_owned(self.at_most_everything(bytes))
            .ok()
    }

    pub fn reserve_or_exceed(&self, bytes: usize) -> Option<OwnedSemaphorePermit> {
        self.try_reserve(bytes)
            .or_else(|| Arc::clone(&self.semaphore).try_acquire_many_owned(0).ok())
    }

    pub async fn reserve(&self, bytes: usize) -> Option<OwnedSemaphorePermit> {
        Arc::clone(&self.semaphore)
            .acquire_many_owned(self.at_most_everything(bytes))
            .await
            .ok()
    }

    pub fn capacity(&self) -> usize {
        self.capacity as usize
    }

    pub fn used(&self) -> usize {
        self.capacity()
            .saturating_sub(self.semaphore.available_permits())
    }

    pub fn is_unused(&self) -> bool {
        self.used() == 0
    }

    fn at_most_everything(&self, bytes: usize) -> u32 {
        u32::try_from(bytes).unwrap_or(u32::MAX).min(self.capacity)
    }
}

#[derive(Debug)]
pub struct EventReservation {
    _in_total: OwnedSemaphorePermit,
    _of_source: Option<OwnedSemaphorePermit>,
    _of_network: Option<OwnedSemaphorePermit>,
}

impl EventReservation {
    pub fn of_client(
        in_total: OwnedSemaphorePermit,
        of_source: OwnedSemaphorePermit,
        of_network: Option<OwnedSemaphorePermit>,
    ) -> Self {
        Self {
            _in_total: in_total,
            _of_source: Some(of_source),
            _of_network: of_network,
        }
    }

    pub fn of_relay(in_total: OwnedSemaphorePermit) -> Self {
        Self {
            _in_total: in_total,
            _of_source: None,
            _of_network: None,
        }
    }
}

#[derive(Debug)]
pub enum Submitter {
    Client {
        client: Client,
        charge: StorageCharge,
    },
    Relay,
}

#[derive(Debug)]
pub struct IncomingEvent {
    pub submitter: Submitter,
    pub live: LiveEvent,
    pub asks_to_vanish: bool,
    pub reservation: EventReservation,
}

impl IncomingEvent {
    pub fn to_write(&self) -> WriteItem<'_> {
        let LiveEvent { event, body } = &self.live;
        match self.asks_to_vanish {
            true => WriteItem::vanish_request(event, body.json()),
            false => WriteItem::event(event, body.json()),
        }
    }
}

#[derive(Debug)]
pub enum WriterTask {
    Store(Box<IncomingEvent>),
    Erase(EraseOrder),
}

impl From<IncomingEvent> for WriterTask {
    fn from(incoming: IncomingEvent) -> Self {
        Self::Store(Box::new(incoming))
    }
}

#[derive(Debug)]
pub struct Delivery {
    pub events: Vec<LiveEvent>,
    _reserved_until_every_worker_is_done: Vec<EventReservation>,
}

impl Delivery {
    pub fn new(events: Vec<LiveEvent>, reservations: Vec<EventReservation>) -> Arc<Self> {
        Arc::new(Self {
            events,
            _reserved_until_every_worker_is_done: reservations,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteResult {
    Decided(WriteOutcome),
    Refused(EventRefusal),
    Membership(MembershipAnswer),
    Failed,
}

impl From<Result<WriteOutcome, GroupRefusal>> for WriteResult {
    fn from(result: Result<WriteOutcome, GroupRefusal>) -> Self {
        match result {
            Ok(outcome) => Self::Decided(outcome),
            Err(refusal) => Self::Refused(EventRefusal::Group(refusal)),
        }
    }
}

#[derive(Debug)]
pub struct Receipt {
    pub conn: ConnId,
    pub event_id: Id,
    pub result: WriteResult,
}

#[derive(Debug)]
pub enum Inbox {
    Written {
        receipts: Vec<Receipt>,
        delivery: Option<Arc<Delivery>>,
    },
    Deliver(Arc<Delivery>),
    Slice(Box<Slice>),
    CloseBlocked,
    Shutdown,
}

#[cfg(test)]
mod tests {
    use sabotenic_proto::signing::SigningKey;

    use super::*;

    fn live_event(tags: usize) -> LiveEvent {
        let tags = vec![vec!["t".to_owned(), "x".to_owned()]; tags];
        let event = SigningKey::from_seed(1).sign_event(1, 1, tags, "hello");
        let mut json = Vec::new();
        event.write_json(&mut json);
        LiveEvent {
            event,
            body: EventBody::from_json(json, &MemoryTotal::default()),
        }
    }

    #[test]
    fn 本文から保存用_json_と送信用末尾を取り出す() {
        let body = EventBody::from_json(b"{}".to_vec(), &MemoryTotal::default());
        assert_eq!(body.json(), b"{}");
        assert_eq!(body.end_of_message().as_ref(), b"{}]");
    }

    #[test]
    fn 本文メモリは共有数にかかわらず_1_回のみ計上し_全解放後に戻る() {
        let send_memory = MemoryTotal::default();
        let body = EventBody::from_json(vec![b' '; 1000], &send_memory);
        let used = send_memory.used();
        assert!((1001..1100).contains(&used), "{used}");
        let mut shared: Vec<Bytes> = (0..100).map(|_| body.end_of_message().clone()).collect();
        drop(body);
        assert_eq!(send_memory.used(), used);
        let last = shared.pop().unwrap().slice(10..20);
        drop(shared);
        assert_eq!(send_memory.used(), used);
        std::thread::spawn(move || drop(last)).join().unwrap();
        assert_eq!(send_memory.used(), 0);
    }

    #[test]
    fn バッファ枠を使い切ると予約できず_返却後に再予約できる() {
        let budget = EventBudget::new(2000);
        assert!(budget.is_unused());
        let first = budget.try_reserve(1000).unwrap();
        assert_eq!(budget.used(), 1000);
        let second = budget.try_reserve(1000).unwrap();
        assert_eq!(budget.used(), budget.capacity());
        assert!(budget.try_reserve(1).is_none());
        drop(first);
        assert!(budget.try_reserve(1000).is_some());
        assert!(!budget.is_unused());
        drop(second);
        assert!(budget.is_unused());
    }

    #[test]
    fn リレー自身のイベントは_枠が空いていれば予約し_無くても待たずに受け付ける() {
        let budget = EventBudget::new(1000);
        let first = budget.reserve_or_exceed(1000).unwrap();
        assert!(budget.try_reserve(1000).is_none());
        let second = budget.reserve_or_exceed(1000).unwrap();
        assert_eq!((first.num_permits(), second.num_permits()), (1000, 0));
        drop(first);
        assert!(budget.try_reserve(1000).is_some());
    }

    #[test]
    fn バッファ枠より大きいイベントでも_1_件なら許可する() {
        let budget = EventBudget::new(1000);
        for bytes in [1001, usize::MAX] {
            let all = budget.try_reserve(bytes).unwrap();
            assert!(budget.try_reserve(1).is_none());
            drop(all);
            assert!(budget.try_reserve(1).is_some());
        }
    }

    #[test]
    fn メモリの見積もりは_タグの要素の数に応じて増える() {
        let (short, tagged) = (live_event(0), live_event(500));
        let of_tags = 500 * 3 * TAG_ELEMENT_OVERHEAD_BYTES;
        assert!(short.memory_estimate() < 2 * EVENT_OVERHEAD_BYTES + short.body.0.len());
        assert!(tagged.memory_estimate() > short.memory_estimate() + of_tags);
    }
}
