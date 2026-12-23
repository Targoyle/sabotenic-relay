use std::collections::HashMap;
use std::ops::ControlFlow;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;

use sabotenic_proto::signing::SigningKey;
use sabotenic_proto::{Event, EventLimits, Filter, KIND_DELETION, KindClass, Pubkey, TagFilter};
use sabotenic_proto::{classify, hex};
use sabotenic_store::{Store, StoreError};

use crate::clock::Clock;
use crate::flow::{
    EventBody, EventBudget, EventReservation, IncomingEvent, LiveEvent, Submitter, WriterTask,
};
use crate::memory::MemoryTotal;
use crate::metrics;

const LONGEST_WAIT_SECS: u64 = 2;
const REMEMBERED_SECS: u64 = 60 * 60;
const MILLIS: u64 = 1000;
pub const NO_LIMITS: EventLimits = EventLimits {
    max_bytes: usize::MAX,
    max_tags: usize::MAX,
    max_tag_elements: usize::MAX,
    max_total_tag_elements: usize::MAX,
};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Subject {
    Address {
        kind: u16,
        identifier: String,
    },
    Pubkey {
        kinds: &'static [u16],
        pubkey: Pubkey,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    pub subject: Subject,
    pub kind: u16,
    pub tags: Vec<Vec<String>>,
    pub content: String,
}

#[derive(Debug, Clone)]
pub struct Publisher {
    drafts: Sender<Draft>,
}

pub struct PublisherThread {
    key: SigningKey,
    store: Store,
    clock: Clock,
    event_budget: EventBudget,
    send_memory: MemoryTotal,
    drafts: Receiver<Draft>,
    writer: Sender<WriterTask>,
    waiting: Vec<Draft>,
    published_at: HashMap<Subject, u64>,
}

pub struct PublisherParts {
    pub key: SigningKey,
    pub store: Store,
    pub clock: Clock,
    pub event_budget: EventBudget,
    pub send_memory: MemoryTotal,
    pub writer: Sender<WriterTask>,
}

impl Subject {
    fn filters(&self, author: Pubkey) -> Vec<Filter> {
        let newest = |kinds: &[u16], tags: Vec<TagFilter>| Filter {
            authors: Some(vec![author]),
            kinds: Some(kinds.to_vec()),
            tags,
            limit: Some(1),
            ..Filter::default()
        };
        let tag = |name: u8, value: String| TagFilter {
            name,
            values: vec![value.into_bytes()],
        };
        match self {
            Self::Address { kind, identifier } => {
                let of_identifier = match classify(*kind) {
                    KindClass::Addressable => vec![tag(b'd', identifier.clone())],
                    _ => Vec::new(),
                };
                let address = format!("{kind}:{}:{identifier}", hex::encode(&author));
                vec![
                    newest(&[*kind], of_identifier),
                    newest(&[KIND_DELETION], vec![tag(b'a', address)]),
                ]
            }
            Self::Pubkey { kinds, pubkey } => {
                vec![newest(kinds, vec![tag(b'p', hex::encode(pubkey))])]
            }
        }
    }
}

impl Draft {
    fn says_the_same_as(&self, event: &Event) -> bool {
        let is_kept_as_one = matches!(
            classify(self.kind),
            KindClass::Replaceable | KindClass::Addressable
        );
        is_kept_as_one
            && self.kind == event.kind
            && self.tags == event.tags
            && self.content == event.content
    }
}

impl Publisher {
    #[cfg(test)]
    pub fn recording() -> (Self, Receiver<Draft>) {
        let (drafts, recorded) = channel();
        (Self { drafts }, recorded)
    }

    pub fn new(parts: PublisherParts) -> (Self, PublisherThread) {
        let PublisherParts {
            key,
            store,
            clock,
            event_budget,
            send_memory,
            writer,
        } = parts;
        let (sender, drafts) = channel();
        let thread = PublisherThread {
            key,
            store,
            clock,
            event_budget,
            send_memory,
            drafts,
            writer,
            waiting: Vec::new(),
            published_at: HashMap::new(),
        };
        (Self { drafts: sender }, thread)
    }

    pub fn publish(&self, draft: Draft) {
        if self.drafts.send(draft).is_err() {
            tracing::error!("cannot publish an event of the relay because its thread has stopped");
        }
    }
}

impl PublisherThread {
    pub fn run(mut self) {
        loop {
            let received = match self.publish_due() {
                Some(wait) => self.drafts.recv_timeout(wait),
                None => self.drafts.recv().map_err(RecvTimeoutError::from),
            };
            match received {
                Ok(draft) => {
                    self.wait_in_line(draft);
                    self.receive_all_sent_so_far();
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        for draft in std::mem::take(&mut self.waiting) {
            self.publish(draft);
        }
    }

    fn receive_all_sent_so_far(&mut self) {
        while let Ok(draft) = self.drafts.try_recv() {
            self.wait_in_line(draft);
        }
    }

    fn wait_in_line(&mut self, draft: Draft) {
        self.waiting.retain(|older| older.subject != draft.subject);
        self.waiting.push(draft);
    }

    fn publish_due(&mut self) -> Option<Duration> {
        let mut shortest: Option<Duration> = None;
        for draft in std::mem::take(&mut self.waiting) {
            match self.time_left(&draft.subject) {
                Some(left) => {
                    shortest = Some(shortest.map_or(left, |shortest| shortest.min(left)));
                    self.waiting.push(draft);
                }
                None => self.publish(draft),
            }
        }
        shortest
    }

    fn time_left(&self, subject: &Subject) -> Option<Duration> {
        let now = self.clock.unix_millis();
        let next = self.published_at.get(subject)?.saturating_add(1);
        let left = next.saturating_mul(MILLIS).saturating_sub(now);
        (1..=LONGEST_WAIT_SECS * MILLIS)
            .contains(&left)
            .then(|| Duration::from_millis(left))
    }

    fn publish(&mut self, draft: Draft) {
        let now = self.clock.unix_millis() / MILLIS;
        self.forget_long_past(now);
        let last = match self.published_at.get(&draft.subject) {
            Some(at) => Some(*at),
            None => match self.newest_stored(&draft.subject, now) {
                Ok(Some(newest)) if draft.says_the_same_as(&newest) => return,
                Ok(newest) => newest.map(|event| event.created_at),
                Err(error) => {
                    tracing::error!(%error, "cannot read the previous event of the relay");
                    None
                }
            },
        };
        let created_at = last.map_or(now, |last| now.max(last.saturating_add(1)));
        let Draft {
            subject,
            kind,
            tags,
            content,
        } = draft;
        self.published_at.insert(subject, created_at);
        let event = self.sign(created_at, kind, tags, content);
        self.send(event);
    }

    fn newest_stored(&self, subject: &Subject, now: u64) -> Result<Option<Event>, StoreError> {
        let mut events = Vec::new();
        for filter in subject.filters(self.key.pubkey()) {
            self.store.query_all(vec![filter], now, |record| {
                match Event::from_json(record.json(), &NO_LIMITS) {
                    Ok(event) => events.push(event),
                    Err(error) => tracing::error!(%error, "cannot read a stored event"),
                }
                ControlFlow::Continue(())
            })?;
        }
        Ok(events.into_iter().max_by_key(|event| event.created_at))
    }

    fn sign(&self, created_at: u64, kind: u16, tags: Vec<Vec<String>>, content: String) -> Event {
        let mut randomness = [0; 32];
        if let Err(error) = getrandom::fill(&mut randomness) {
            tracing::warn!(%error, "signing an event of the relay without random numbers");
        }
        self.key
            .sign_event_with_randomness(created_at, kind, tags, content, &randomness)
    }

    fn send(&self, event: Event) {
        let mut json = Vec::new();
        event.write_json(&mut json);
        let live = LiveEvent {
            body: EventBody::from_json(json, &self.send_memory),
            event,
        };
        let Some(in_total) = self.event_budget.reserve_or_exceed(live.memory_estimate()) else {
            return tracing::error!("cannot store an event of the relay without a memory budget");
        };
        let incoming = IncomingEvent {
            submitter: Submitter::Relay,
            asks_to_vanish: false,
            reservation: EventReservation::of_relay(in_total),
            live,
        };
        match self.writer.send(incoming.into()) {
            Ok(()) => metrics::count_requested_write(),
            Err(_) => {
                tracing::error!(
                    "cannot store an event of the relay because the writer has stopped"
                );
            }
        }
    }

    fn forget_long_past(&mut self, now: u64) {
        self.published_at
            .retain(|_, at| at.saturating_add(REMEMBERED_SECS) >= now);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use sabotenic_store::WriteOutcome;

    use super::*;
    use crate::test_support::{TemporaryDir, temporary_store};

    const NOW: u64 = 1_700_000_000;
    const LIST: u16 = 13534;
    const ROLE: u16 = 33534;
    const ADDED: u16 = 8000;
    const REMOVED: u16 = 8001;

    struct Bench {
        thread: PublisherThread,
        publisher: Publisher,
        written: Receiver<WriterTask>,
        store: Store,
        millis: Arc<AtomicU64>,
        _dir: TemporaryDir,
    }

    fn bench() -> Bench {
        let (store, dir) = temporary_store(8 << 20);
        let (writer, written) = channel();
        let millis = Arc::new(AtomicU64::new(NOW * MILLIS + 400));
        let (publisher, thread) = Publisher::new(PublisherParts {
            key: SigningKey::from_seed(1),
            store: store.clone(),
            clock: Clock::showing(Arc::clone(&millis)),
            event_budget: EventBudget::new(1),
            send_memory: MemoryTotal::default(),
            writer,
        });
        Bench {
            thread,
            publisher,
            written,
            store,
            millis,
            _dir: dir,
        }
    }

    fn tags(name: &str, value: &str) -> Vec<Vec<String>> {
        vec![
            vec!["-".to_owned()],
            vec![name.to_owned(), value.to_owned()],
        ]
    }

    fn list(member: &str) -> Draft {
        Draft {
            subject: Subject::Address {
                kind: LIST,
                identifier: String::new(),
            },
            kind: LIST,
            tags: tags("member", member),
            content: String::new(),
        }
    }

    fn role(identifier: &str, content: &str) -> Draft {
        Draft {
            subject: Subject::Address {
                kind: ROLE,
                identifier: identifier.to_owned(),
            },
            kind: ROLE,
            tags: tags("d", identifier),
            content: content.to_owned(),
        }
    }

    fn change_of(kind: u16, member: u64) -> Draft {
        let pubkey = SigningKey::from_seed(member).pubkey();
        Draft {
            subject: Subject::Pubkey {
                kinds: &[ADDED, REMOVED],
                pubkey,
            },
            kind,
            tags: tags("p", &hex::encode(&pubkey)),
            content: String::new(),
        }
    }

    fn store_signed(store: &Store, event: &Event) {
        let mut json = Vec::new();
        event.verify_and_write_json(&mut json).unwrap();
        let written = store.write_batch([(event, &json[..])], NOW, 4096).unwrap();
        assert!(
            matches!(
                written.outcomes[..],
                [WriteOutcome::Stored | WriteOutcome::Replaced]
            ),
            "{:?}",
            written.outcomes
        );
    }

    fn event_of_the_relay(task: WriterTask) -> Event {
        match task {
            WriterTask::Store(incoming) if matches!(incoming.submitter, Submitter::Relay) => {
                incoming.live.event
            }
            other => panic!("リレーのイベントが届くはず: {other:?}"),
        }
    }

    impl Bench {
        fn ask(&mut self, drafts: impl IntoIterator<Item = Draft>) -> Vec<Event> {
            for draft in drafts {
                self.publisher.publish(draft);
            }
            self.thread.receive_all_sent_so_far();
            self.pass(Duration::ZERO)
        }

        fn pass(&mut self, time: Duration) -> Vec<Event> {
            let millis = u64::try_from(time.as_millis()).unwrap();
            self.millis.fetch_add(millis, Ordering::Relaxed);
            self.thread.publish_due();
            self.store_all()
        }

        fn store_all(&self) -> Vec<Event> {
            let events: Vec<Event> = self.written.try_iter().map(event_of_the_relay).collect();
            for event in &events {
                store_signed(&self.store, event);
            }
            events
        }

        fn restart(&mut self) {
            self.thread.published_at.clear();
        }

        fn stored(&self, kind: u16) -> Vec<Event> {
            let filter = Filter {
                kinds: Some(vec![kind]),
                ..Filter::default()
            };
            let mut events = Vec::new();
            self.store
                .query_all(vec![filter], NOW, |record| {
                    events.push(Event::from_json(record.json(), &NO_LIMITS).unwrap());
                    ControlFlow::Continue(())
                })
                .unwrap();
            events
        }
    }

    fn times(events: &[Event]) -> Vec<u64> {
        events.iter().map(|event| event.created_at).collect()
    }

    #[test]
    fn 同じ秒の更新は次の秒まで待ち_最後の内容だけを_より新しい時刻で発行する() {
        let mut bench = bench();
        let first = bench.ask([list("a")]);
        assert_eq!(times(&first), [NOW]);
        assert!(bench.ask([list("b")]).is_empty());
        assert!(bench.ask([list("c"), list("d")]).is_empty());
        assert!(bench.pass(Duration::from_millis(599)).is_empty());
        let second = bench.pass(Duration::from_millis(1));
        assert_eq!(times(&second), [NOW + 1]);
        assert_eq!(second[0].tags, list("d").tags);
        assert_eq!(bench.stored(LIST), second);
        assert!(bench.pass(Duration::from_secs(10)).is_empty());
    }

    #[test]
    fn 待つ時間は次の秒までで_時計が大きく戻ったときは待たずに_前回より後の時刻にする() {
        let mut bench = bench();
        let subject = list("a").subject;
        let mut time_left = |published_at| {
            let published = &mut bench.thread.published_at;
            published.insert(subject.clone(), published_at);
            bench.thread.time_left(&subject)
        };
        assert_eq!(time_left(NOW - 1), None);
        assert_eq!(time_left(NOW), Some(Duration::from_millis(600)));
        assert_eq!(time_left(NOW + 1), Some(Duration::from_millis(1600)));
        assert_eq!(time_left(NOW + 2), None);
        assert_eq!(time_left(u64::MAX), None);

        bench
            .thread
            .published_at
            .insert(list("a").subject, NOW + 5000);
        assert_eq!(times(&bench.ask([list("b")])), [NOW + 5001]);
    }

    #[test]
    fn 起動し直しても_保存済みの前回より後の時刻にし_同じ内容なら発行しない() {
        let mut bench = bench();
        let key = SigningKey::from_seed(1);
        store_signed(
            &bench.store,
            &key.sign_event(NOW + 100, LIST, list("a").tags, ""),
        );
        assert!(bench.ask([list("a")]).is_empty());
        assert_eq!(times(&bench.ask([list("b")])), [NOW + 101]);
        bench.restart();
        assert!(bench.ask([list("b")]).is_empty());
        assert_eq!(times(&bench.ask([list("a")])), [NOW + 102]);
        assert_eq!(bench.stored(LIST)[0].tags, list("a").tags);
    }

    #[test]
    fn ほかの公開鍵が署名した同じ種類のイベントは_前回とみなさない() {
        let mut bench = bench();
        let other = SigningKey::from_seed(2);
        store_signed(
            &bench.store,
            &other.sign_event(NOW + 100, LIST, list("a").tags, ""),
        );
        assert_eq!(times(&bench.ask([list("a")])), [NOW]);
    }

    #[test]
    fn 識別子の異なるものは_互いに待たず_それぞれの前回と比べる() {
        let mut bench = bench();
        let published = bench.ask([role("a", "1"), role("b", "1"), list("a")]);
        assert_eq!(times(&published), [NOW; 3]);
        bench.restart();
        let published = bench.ask([role("a", "1"), role("b", "2")]);
        assert_eq!(times(&published), [NOW + 1]);
        assert_eq!(published[0].tags, role("b", "").tags);
    }

    #[test]
    fn 削除したあとに同じ識別子で発行すると_削除依頼より後の時刻になって残る() {
        let mut bench = bench();
        let author = hex::encode(&SigningKey::from_seed(1).pubkey());
        let deletion = Draft {
            kind: KIND_DELETION,
            tags: vec![vec!["a".to_owned(), format!("{ROLE}:{author}:a")]],
            ..role("a", "")
        };
        bench.ask([role("a", "1")]);
        bench.restart();
        assert_eq!(times(&bench.ask([deletion])), [NOW + 1]);
        assert!(bench.stored(ROLE).is_empty());
        bench.restart();
        assert_eq!(times(&bench.ask([role("a", "1")])), [NOW + 2]);
        assert_eq!(bench.stored(ROLE).len(), 1);
    }

    #[test]
    fn 同じ公開鍵の追加と削除は_前後が入れ替わらない時刻にする() {
        let mut bench = bench();
        assert_eq!(times(&bench.ask([change_of(ADDED, 2)])), [NOW]);
        let published = bench.ask([change_of(REMOVED, 2), change_of(ADDED, 3)]);
        assert_eq!(times(&published), [NOW]);
        assert_eq!(published[0].tags, change_of(ADDED, 3).tags);
        let published = bench.pass(Duration::from_secs(1));
        assert_eq!(times(&published), [NOW + 1]);
        assert_eq!(published[0].kind, REMOVED);
        bench.restart();
        assert_eq!(times(&bench.ask([change_of(ADDED, 2)])), [NOW + 2]);
        assert_eq!(bench.stored(ADDED).len(), 3);
    }

    #[test]
    fn 依頼する側がすべて終わったら_待っていた分もすぐに発行して止まる() {
        let Bench {
            thread,
            publisher,
            written,
            ..
        } = bench();
        for member in ["a", "b", "c"] {
            publisher.publish(list(member));
        }
        let running = std::thread::spawn(move || thread.run());
        publisher.publish(role("a", ""));
        drop(publisher);
        running.join().unwrap();
        let events: Vec<_> = written.iter().map(event_of_the_relay).collect();
        let last_list = events.iter().rfind(|event| event.kind == LIST).unwrap();
        assert_eq!(last_list.tags, list("c").tags);
        assert_eq!(events.iter().filter(|event| event.kind == ROLE).count(), 1);
        for event in &events {
            event.verify(&mut Vec::new()).unwrap();
        }
    }
}
