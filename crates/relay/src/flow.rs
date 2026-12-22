use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bytes::Bytes;
use sabotenic_proto::{Event, Id, RelayMessage};
use sabotenic_store::WriteOutcome;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::query::Slice;

const EVENT_OVERHEAD_BYTES: usize = 512;
const TAG_ELEMENT_OVERHEAD_BYTES: usize = 64;

pub type WorkerIndex = usize;
pub type ConnId = u64;

#[derive(Debug, Clone, Default)]
pub struct SendMemory(Arc<AtomicUsize>);

impl SendMemory {
    pub fn used(&self) -> usize {
        self.0.load(Ordering::Relaxed)
    }

    pub fn share(&self) -> MemoryShare {
        MemoryShare {
            total: self.clone(),
            bytes: 0,
        }
    }
}

#[derive(Debug)]
pub struct MemoryShare {
    total: SendMemory,
    bytes: usize,
}

impl MemoryShare {
    pub fn set(&mut self, bytes: usize) {
        let SendMemory(total) = &self.total;
        if bytes > self.bytes {
            total.fetch_add(bytes - self.bytes, Ordering::Relaxed);
        } else if bytes < self.bytes {
            total.fetch_sub(self.bytes - bytes, Ordering::Relaxed);
        }
        self.bytes = bytes;
    }
}

impl Drop for MemoryShare {
    fn drop(&mut self) {
        self.set(0);
    }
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
    pub fn from_json(mut json: Vec<u8>, send_memory: &SendMemory) -> Self {
        json.extend_from_slice(RelayMessage::EVENT_SUFFIX);
        json.shrink_to_fit();
        let mut share = send_memory.share();
        share.set(json.capacity());
        Self(Bytes::from_owner(CountedJson {
            json,
            _counted_until_the_last_holder_is_done: share,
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
    send_memory: SendMemory,
}

impl EventBudget {
    pub fn new(bytes: usize) -> Self {
        let capacity = u32::try_from(bytes).unwrap_or(u32::MAX);
        Self {
            semaphore: Arc::new(Semaphore::new(capacity as usize)),
            capacity,
            send_memory: SendMemory::default(),
        }
    }

    pub fn send_memory(&self) -> &SendMemory {
        &self.send_memory
    }

    pub fn try_reserve(&self, event: &LiveEvent) -> Option<OwnedSemaphorePermit> {
        Arc::clone(&self.semaphore)
            .try_acquire_many_owned(self.cost(event))
            .ok()
    }

    pub async fn reserve(&self, event: &LiveEvent) -> Option<OwnedSemaphorePermit> {
        Arc::clone(&self.semaphore)
            .acquire_many_owned(self.cost(event))
            .await
            .ok()
    }

    fn cost(&self, event: &LiveEvent) -> u32 {
        u32::try_from(event.memory_estimate())
            .unwrap_or(u32::MAX)
            .min(self.capacity)
    }
}

#[derive(Debug)]
pub struct IncomingEvent {
    pub worker: WorkerIndex,
    pub conn: ConnId,
    pub live: LiveEvent,
    pub budget: OwnedSemaphorePermit,
}

#[derive(Debug)]
pub struct Delivery {
    pub events: Vec<LiveEvent>,
    _budget_until_every_worker_is_done: OwnedSemaphorePermit,
}

impl Delivery {
    pub fn new(events: Vec<LiveEvent>, budget: OwnedSemaphorePermit) -> Arc<Self> {
        Arc::new(Self {
            events,
            _budget_until_every_worker_is_done: budget,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteResult {
    Decided(WriteOutcome),
    Failed,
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
            body: EventBody::from_json(json, &SendMemory::default()),
        }
    }

    #[test]
    fn 本文から保存する_json_と送る末尾を取り出す() {
        let body = EventBody::from_json(b"{}".to_vec(), &SendMemory::default());
        assert_eq!(body.json(), b"{}");
        assert_eq!(body.end_of_message().as_ref(), b"{}]");
    }

    #[test]
    fn 本文のメモリは_何人で共有しても_1_回だけ数え_最後の共有が消えたら戻る() {
        let send_memory = SendMemory::default();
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
    fn 枠を使い切ると予約できず_返せばまた予約できる() {
        let event = live_event(0);
        let budget = EventBudget::new(event.memory_estimate() * 2);
        let first = budget.try_reserve(&event).unwrap();
        let _second = budget.try_reserve(&event).unwrap();
        assert!(budget.try_reserve(&event).is_none());
        drop(first);
        assert!(budget.try_reserve(&event).is_some());
    }

    #[test]
    fn 枠より大きいイベントでも一件なら通る() {
        let budget = EventBudget::new(1000);
        let event = live_event(500);
        assert!(event.memory_estimate() > 1000);
        let all = budget.try_reserve(&event).unwrap();
        assert!(budget.try_reserve(&live_event(0)).is_none());
        drop(all);
        assert!(budget.try_reserve(&live_event(0)).is_some());
    }
}
