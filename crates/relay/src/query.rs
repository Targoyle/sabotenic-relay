use std::ops::ControlFlow;
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use bytes::Bytes;
use sabotenic_proto::{EoseHint, Filter, HyperLogLog, RelayMessage, SubscriptionId};
use sabotenic_store::{Completeness, Count, Progress, Query, Record, Store, StoreError, Viewer};
use sabotenic_subs::estimate_memory;
use sabotenic_ws::{OpCode, encode_header};
use tokio::sync::mpsc;

use crate::flow::{ConnId, Inbox, WorkerIndex};
use crate::load::Load;
use crate::memory::{MemoryShare, MemoryTotal};
use crate::metrics;
use crate::policy::Weight;
use crate::search::{SearchError, SearchIndex, SearchQuery};
use crate::sync::SyncJob;

const QUERY_BYTES: usize = 2048;
const FILTER_BYTES: usize = 1024;
const SOURCE_BYTES: usize = 40;
const TAG_VALUE_BYTES: usize = size_of::<Vec<u8>>() + 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestLoad {
    pub while_running: Load,
    pub after_running: Load,
}

impl RequestLoad {
    pub fn of_req(
        filters: &[Filter],
        weight: Weight,
        viewer: &Viewer,
        index: Option<&SearchIndex>,
    ) -> Self {
        let open = Load {
            values: weight.after_running(),
            bytes: estimate_memory(filters),
        };
        let searches = index.map_or(0, |index| SearchQuery::most_memory(index, filters));
        let running = memory_estimate(filters, weight, viewer).saturating_add(searches);
        Self {
            while_running: Load {
                values: weight.while_running(),
                bytes: open.bytes.saturating_add(running),
            },
            after_running: open,
        }
    }

    pub fn of_count(filters: &[Filter], weight: Weight, viewer: &Viewer) -> Self {
        Self {
            while_running: Load {
                values: weight.while_running(),
                bytes: memory_estimate(filters, weight, viewer) + size_of::<HyperLogLog>(),
            },
            after_running: Load::default(),
        }
    }

    pub fn of_sync(weight: Weight) -> Self {
        Self {
            while_running: Load {
                values: weight.while_running(),
                bytes: 0,
            },
            after_running: Load::default(),
        }
    }
}

#[derive(Debug)]
pub struct QueryJob {
    pub worker: WorkerIndex,
    pub conn: ConnId,
    pub work: Work,
}

#[derive(Debug)]
pub enum Work {
    Stored(StoredQuery),
    Count(CountQuery),
    Sync(Box<SyncJob>),
}

#[derive(Debug)]
pub struct Reading {
    pub viewer: Viewer,
    pub filters: Vec<Filter>,
    pub weight: Weight,
    pub now: u64,
}

impl Reading {
    fn memory_estimate(&self) -> usize {
        memory_estimate(&self.filters, self.weight, &self.viewer)
    }
}

#[derive(Debug)]
pub struct StoredQuery {
    pub subscription_serial: u64,
    event_prefix: Box<[u8]>,
    query: Query,
    search: Option<SearchQuery>,
    sends_hints: bool,
    _memory: MemoryShare,
}

impl StoredQuery {
    pub fn new(
        subscription_serial: u64,
        event_prefix: Box<[u8]>,
        reading: Reading,
        search: Option<SearchQuery>,
        memory: &MemoryTotal,
    ) -> Self {
        let of_search = search.as_ref().map_or(0, search_memory_estimate);
        Self {
            subscription_serial,
            event_prefix,
            _memory: memory.share_of(reading.memory_estimate() + of_search),
            query: Query::for_viewer(reading.filters, reading.now, reading.viewer),
            search,
            sends_hints: false,
        }
    }

    pub fn sending_hints(self, sends_hints: bool) -> Self {
        Self {
            sends_hints,
            ..self
        }
    }

    pub fn is_done(&self) -> bool {
        self.query.is_done() && self.search.as_ref().is_none_or(SearchQuery::is_done)
    }

    pub fn completeness(&self, store: &Store) -> Completeness {
        if !self.sends_hints || self.search.is_some() {
            return Completeness::Unknown;
        }
        store.completeness(&self.query).unwrap_or_else(|error| {
            tracing::error!(%error, "cannot tell whether all the stored events were sent");
            Completeness::Unknown
        })
    }

    pub fn suggests_authentication(&self) -> bool {
        let of_search = self.search.as_ref();
        self.sends_hints
            && (self.query.may_have_withheld()
                || of_search.is_some_and(SearchQuery::may_have_withheld))
    }

    fn effort(&self) -> u64 {
        let of_search = self.search.as_ref().map_or(0, SearchQuery::effort);
        self.query.effort().saturating_add(of_search)
    }

    fn advance(
        &mut self,
        store: &Store,
        limits: SliceLimits,
        frames: &mut Vec<u8>,
    ) -> Result<Progress, SearchError> {
        let prefix = &self.event_prefix;
        let on_event = |record: &Record<'_>| {
            write_event_frame(prefix, record.json(), frames);
            if frames.len() < limits.bytes {
                ControlFlow::Continue(())
            } else {
                ControlFlow::Break(())
            }
        };
        if !self.query.is_done() {
            store.query_step(&mut self.query, limits.budget, on_event)?;
        } else if let Some(search) = &mut self.search {
            search.step(store, &self.query, limits.budget, on_event)?;
        }
        Ok(if self.is_done() {
            Progress::Done
        } else {
            Progress::More
        })
    }
}

#[derive(Debug)]
pub struct CountQuery {
    pub id: SubscriptionId,
    pub load: RequestLoad,
    count: Count,
    _memory: MemoryShare,
}

impl CountQuery {
    pub fn new(id: SubscriptionId, reading: Reading, memory: &MemoryTotal) -> Self {
        let load = RequestLoad::of_count(&reading.filters, reading.weight, &reading.viewer);
        Self {
            id,
            load,
            _memory: memory.share_of(load.while_running.bytes),
            count: Count::for_viewer(reading.filters, reading.now, reading.viewer),
        }
    }

    pub fn total(&self) -> u64 {
        self.count.total()
    }

    pub fn hll(&self) -> Option<&HyperLogLog> {
        self.count.hll()
    }
}

pub fn memory_estimate(filters: &[Filter], weight: Weight, viewer: &Viewer) -> usize {
    let values: usize = filters.iter().map(value_bytes).sum();
    let sources = weight.sources * SOURCE_BYTES;
    QUERY_BYTES + filters.len() * FILTER_BYTES + values + sources + viewer.memory_usage()
}

fn search_memory_estimate(search: &SearchQuery) -> usize {
    let filters: usize = search
        .filters()
        .map(|filter| FILTER_BYTES + value_bytes(filter))
        .sum();
    filters + search.memory_estimate()
}

fn value_bytes(filter: &Filter) -> usize {
    fn allocated<T>(values: &Vec<T>) -> usize {
        values.capacity() * size_of::<T>()
    }
    let tags: usize = filter
        .tags
        .iter()
        .flat_map(|tag| &tag.values)
        .map(|value| TAG_VALUE_BYTES + value.capacity())
        .sum();
    allocated(&filter.tags)
        + filter.ids.as_ref().map_or(0, allocated)
        + filter.authors.as_ref().map_or(0, allocated)
        + filter.kinds.as_ref().map_or(0, allocated)
        + tags
}

pub fn eose_hints(completeness: Completeness, suggests_auth: bool) -> &'static [EoseHint] {
    match (completeness, suggests_auth) {
        (Completeness::Complete, false) => &[EoseHint::Finish],
        (Completeness::Complete, true) => &[EoseHint::Auth, EoseHint::Finish],
        (Completeness::HasMore, false) => &[EoseHint::More],
        (Completeness::HasMore, true) => &[EoseHint::Auth, EoseHint::More],
        (Completeness::Unknown, false) => &[],
        (Completeness::Unknown, true) => &[EoseHint::Auth],
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SliceEnd {
    More,
    Done,
    TooMuchWork,
    Failed,
}

#[derive(Debug)]
pub struct Slice {
    pub job: QueryJob,
    pub frames: Bytes,
    pub end: SliceEnd,
    pub completeness: Completeness,
}

#[derive(Debug, Clone, Copy)]
pub struct SliceLimits {
    pub budget: usize,
    pub bytes: usize,
    pub max_effort: u64,
}

pub fn run_query_thread(
    store: &Store,
    limits: SliceLimits,
    jobs: &Mutex<mpsc::Receiver<QueryJob>>,
    inboxes: &[mpsc::Sender<Inbox>],
) {
    while let Some(job) = next_job(jobs) {
        let worker = job.worker;
        let started_at = Instant::now();
        let slice = run_slice(store, limits, job);
        metrics::count_query_time(started_at.elapsed());
        if let Some(inbox) = inboxes.get(worker) {
            let _ = inbox.blocking_send(Inbox::Slice(Box::new(slice)));
        }
    }
}

fn next_job(jobs: &Mutex<mpsc::Receiver<QueryJob>>) -> Option<QueryJob> {
    jobs.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .blocking_recv()
}

pub fn run_slice(store: &Store, limits: SliceLimits, mut job: QueryJob) -> Slice {
    let mut frames = Vec::new();
    let progress = match &mut job.work {
        Work::Stored(stored) => stored.advance(store, limits, &mut frames),
        Work::Count(count) => store
            .count_step(&mut count.count, limits.budget)
            .map_err(SearchError::from),
        Work::Sync(sync) => sync
            .advance(store, limits.budget, &mut frames)
            .map_err(SearchError::from),
    };
    let effort = match &job.work {
        Work::Stored(stored) => stored.effort(),
        Work::Count(count) => count.count.effort(),
        Work::Sync(sync) => sync.effort(),
    };
    let unfinished = if effort > limits.max_effort {
        SliceEnd::TooMuchWork
    } else {
        SliceEnd::More
    };
    let end = match progress {
        Ok(Progress::More) => unfinished,
        Ok(Progress::Done) => SliceEnd::Done,
        Err(SearchError::Store(StoreError::Corrupt(reason))) => {
            tracing::error!(reason, "skipping a corrupt record and continuing the query");
            unfinished
        }
        Err(error) => {
            tracing::error!(%error, "query failed");
            SliceEnd::Failed
        }
    };
    let completeness = match &job.work {
        Work::Stored(stored) if end == SliceEnd::Done => stored.completeness(store),
        _ => Completeness::Unknown,
    };
    frames.shrink_to_fit();
    Slice {
        job,
        frames: Bytes::from(frames),
        end,
        completeness,
    }
}

fn write_event_frame(prefix: &[u8], json: &[u8], out: &mut Vec<u8>) {
    let len = prefix.len() + json.len() + RelayMessage::EVENT_SUFFIX.len();
    let header = encode_header(OpCode::Text, len, true);
    out.reserve(header.len() + len);
    out.extend_from_slice(&header);
    out.extend_from_slice(prefix);
    out.extend_from_slice(json);
    out.extend_from_slice(RelayMessage::EVENT_SUFFIX);
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use sabotenic_proto::TagFilter;
    use sabotenic_proto::signing::SigningKey;
    use sabotenic_store::ReadRules;
    use sabotenic_ws::{Decoder, DecoderConfig, Message, Role};

    use super::*;
    use crate::search::SearchIndex;
    use crate::test_support::{TemporaryDir, temporary_store};

    const EVENTS: u64 = 30;

    fn filled_store() -> (Store, TemporaryDir) {
        let (store, dir) = temporary_store(8 * 1024 * 1024);
        let key = SigningKey::from_seed(1);
        let events: Vec<_> = (0..EVENTS)
            .map(|i| {
                let tags = vec![vec!["t".to_owned(), "x".to_owned()]];
                let event = key.sign_event(1000 + i, 1, tags, format!("note {i}"));
                let mut json = Vec::new();
                event.write_json(&mut json);
                (event, json)
            })
            .collect();
        let items = events.iter().map(|(event, json)| (event, &json[..]));
        let written = store.write_batch(items, 2000, usize::MAX).unwrap();
        assert_eq!(written.outcomes.len(), events.len());
        (store, dir)
    }

    fn reading(filters: Vec<Filter>) -> Reading {
        Reading {
            viewer: Viewer::default(),
            weight: Weight::of_req(&filters),
            filters,
            now: 2000,
        }
    }

    fn stored_job() -> QueryJob {
        let mut prefix = Vec::new();
        RelayMessage::write_event_prefix("s", &mut prefix);
        let reading = reading(vec![Filter::default()]);
        let stored = StoredQuery::new(1, prefix.into(), reading, None, &MemoryTotal::default());
        QueryJob {
            worker: 0,
            conn: 0,
            work: Work::Stored(stored),
        }
    }

    fn count_job() -> QueryJob {
        count_job_of(Filter::default())
    }

    fn count_job_with_hll() -> QueryJob {
        let job = count_job_of(Filter {
            tags: vec![TagFilter {
                name: b't',
                values: vec![b"x".to_vec()],
            }],
            ..Filter::default()
        });
        assert!(matches!(&job.work, Work::Count(count) if count.hll().is_some()));
        job
    }

    fn count_job_of(filter: Filter) -> QueryJob {
        let id = SubscriptionId::new("c").unwrap();
        let reading = reading(vec![filter]);
        QueryJob {
            worker: 0,
            conn: 0,
            work: Work::Count(CountQuery::new(id, reading, &MemoryTotal::default())),
        }
    }

    fn texts(frames: &[u8]) -> Vec<String> {
        let mut frames = frames.to_vec();
        let mut input = &mut frames[..];
        let mut decoder = Decoder::new(DecoderConfig {
            role: Role::Client,
            ..DecoderConfig::default()
        });
        let mut texts = Vec::new();
        while let Some(message) = decoder.decode(&mut input).unwrap() {
            match message {
                Message::Text(text) => texts.push(text.to_owned()),
                other => panic!("テキストのはず: {other:?}"),
            }
        }
        texts
    }

    fn run_to_end(store: &Store, limits: SliceLimits, mut job: QueryJob) -> (Vec<Slice>, usize) {
        let mut slices = Vec::new();
        loop {
            let slice = run_slice(store, limits, job);
            let (frames, end) = (slice.frames.clone(), slice.end);
            job = slice.job;
            slices.push(Slice {
                job: stored_job(),
                frames,
                end,
                completeness: slice.completeness,
            });
            if end == SliceEnd::Done {
                let count = slices.len();
                return (slices, count);
            }
        }
    }

    #[test]
    fn 処理コストとバイト数のどちらでもスライス境界で区切る() {
        let (store, _dir) = filled_store();
        for limits in [
            SliceLimits {
                budget: 4,
                bytes: usize::MAX,
                max_effort: u64::MAX,
            },
            SliceLimits {
                budget: usize::MAX,
                bytes: 1000,
                max_effort: u64::MAX,
            },
        ] {
            let (slices, count) = run_to_end(&store, limits, stored_job());
            assert!(count > 3, "{limits:?} で {count} 回");
            let all: Vec<String> = slices.iter().flat_map(|s| texts(&s.frames)).collect();
            assert_eq!(all.len() as u64, EVENTS);
            assert!(all[0].starts_with(r#"["EVENT","s",{"id":""#));
            assert!(all[0].contains("note 29") && all[0].ends_with("\"}]"));
            assert!(all.last().unwrap().contains("note 0"));
        }
    }

    #[test]
    fn 全件を送ったかは最後のスライスだけが示し_求めないか検索があれば示さない() {
        let (store, _dir) = filled_store();
        let limits = SliceLimits {
            budget: 4,
            bytes: usize::MAX,
            max_effort: u64::MAX,
        };
        let index = Arc::new(SearchIndex::new(vec![1], 10));
        let reported = |limit, is_wanted, has_search: bool| {
            let filters = vec![Filter {
                limit: Some(limit),
                ..Filter::default()
            }];
            let search = has_search.then(|| {
                SearchQuery::new(&index, vec![], Viewer::default(), 2000, &mut Vec::new())
            });
            let memory = MemoryTotal::default();
            let stored = StoredQuery::new(1, Box::default(), reading(filters), search, &memory)
                .sending_hints(is_wanted);
            let mut job = stored_job();
            job.work = Work::Stored(stored);
            let (mut slices, _) = run_to_end(&store, limits, job);
            let last = slices.pop().unwrap();
            assert!(slices.len() > 3);
            for slice in slices {
                assert_eq!(slice.completeness, Completeness::Unknown);
            }
            eose_hints(last.completeness, false)
        };
        assert_eq!(reported(EVENTS + 1, true, false), [EoseHint::Finish]);
        assert_eq!(reported(EVENTS, true, false), [EoseHint::Finish]);
        assert_eq!(reported(EVENTS - 1, true, false), [EoseHint::More]);
        for limit in [EVENTS, EVENTS - 1] {
            assert_eq!(reported(limit, false, false), []);
            assert_eq!(reported(limit, true, true), []);
        }
    }

    #[test]
    fn count_クエリもスライス単位で集計する() {
        let (store, _dir) = filled_store();
        let limits = SliceLimits {
            budget: 7,
            bytes: 1,
            max_effort: u64::MAX,
        };
        for new_job in [count_job, count_job_with_hll] {
            let mut job = new_job();
            let mut slices = 0;
            loop {
                let slice = run_slice(&store, limits, job);
                slices += 1;
                assert!(slice.frames.is_empty());
                job = slice.job;
                if slice.end == SliceEnd::Done {
                    break;
                }
            }
            assert!(slices > 3);
            assert!(matches!(&job.work, Work::Count(count) if count.total() == EVENTS));
        }
    }

    #[test]
    fn 累計コストが上限を超えたら途中でも打ち切る() {
        let (store, _dir) = filled_store();
        let limits = |max_effort| SliceLimits {
            budget: 10,
            bytes: usize::MAX,
            max_effort,
        };
        for new_job in [stored_job, count_job, count_job_with_hll] {
            let ends = |max_effort| {
                let mut job = new_job();
                let mut ends = Vec::new();
                while !matches!(ends.last(), Some(SliceEnd::Done | SliceEnd::TooMuchWork)) {
                    let slice = run_slice(&store, limits(max_effort), job);
                    ends.push(slice.end);
                    job = slice.job;
                }
                ends
            };
            let whole = ends(u64::MAX);
            assert_eq!(whole.last(), Some(&SliceEnd::Done));
            let cut = ends(25);
            assert_eq!(cut.last(), Some(&SliceEnd::TooMuchWork));
            assert!((2..whole.len()).contains(&cut.len()), "{cut:?} {whole:?}");
        }
    }

    #[test]
    fn 接続元への計上量は_索引と問い合わせが全体に計上する量以上になり_eose_の後も索引の分が残る() {
        const SUBSCRIPTIONS: u8 = 100;
        let long_values = |n: u8| Filter {
            tags: vec![TagFilter {
                name: b'r',
                values: (0..10)
                    .map(|i| [vec![n, i], vec![0; 1000]].concat())
                    .collect(),
            }],
            ..Filter::default()
        };
        let pairs = |n: u8| Filter {
            authors: Some((0..64).map(|i| [n ^ i; 32]).collect()),
            kinds: Some((0..64).collect()),
            ..Filter::default()
        };
        let requests: [&dyn Fn(u8) -> Vec<Filter>; 4] = [
            &|_| vec![Filter::default()],
            &|n| vec![long_values(n)],
            &|n| vec![pairs(n)],
            &|n| vec![long_values(n), pairs(n)],
        ];
        let viewer = Viewer::new(ReadRules::default(), &[[1; 32], [2; 32]]);
        for request in requests {
            let mut index = sabotenic_subs::SubIndex::new();
            let memory = MemoryTotal::default();
            let (mut open, mut queries) = (0, Vec::new());
            for n in 0..SUBSCRIPTIONS {
                let filters = request(n);
                let weight = Weight::of_req(&filters);
                let load = RequestLoad::of_req(&filters, weight, &viewer, None);
                index.insert(n, &filters);
                open += load.after_running.bytes;
                let reading = Reading {
                    viewer: viewer.clone(),
                    ..reading(filters)
                };
                queries.push(StoredQuery::new(1, Box::default(), reading, None, &memory));
                let running = load.while_running.bytes - load.after_running.bytes;
                assert!(memory.used() <= running * queries.len());
            }
            let of_index = index.memory_in_use();
            assert!(of_index <= open, "{of_index} {open}");
        }
    }

    #[test]
    fn 認証済みの公開鍵と_count_のレジスタは接続元と全体の両方に計上し_同期は値の数だけを計上する()
    {
        let filters = vec![Filter {
            authors: Some(vec![[7; 32]; 10]),
            ..Filter::default()
        }];
        let weight = Weight::of_count(&filters);
        let viewer_with = |pubkeys: u8| {
            let pubkeys: Vec<_> = (0..pubkeys).map(|n| [n; 32]).collect();
            Viewer::new(ReadRules::default(), &pubkeys)
        };
        let bytes_of = |viewer: &Viewer| {
            let of_req = RequestLoad::of_req(&filters, weight, viewer, None);
            let of_count = RequestLoad::of_count(&filters, weight, viewer);
            assert_eq!(of_count.after_running, Load::default());
            let memory = MemoryTotal::default();
            let reading = Reading {
                viewer: viewer.clone(),
                ..reading(filters.clone())
            };
            let count = CountQuery::new(SubscriptionId::new("c").unwrap(), reading, &memory);
            assert_eq!(count.load, of_count);
            assert_eq!(memory.used(), of_count.while_running.bytes);
            let running = of_req.while_running.saturating_sub(of_req.after_running);
            (running.bytes, of_count.while_running.bytes)
        };
        let (req, count) = bytes_of(&viewer_with(0));
        assert_eq!(count - req, size_of::<HyperLogLog>());
        assert_eq!(bytes_of(&viewer_with(16)), (req + 16 * 32, count + 16 * 32));

        let of_sync = RequestLoad::of_sync(weight);
        let values = Load {
            values: 10,
            bytes: 0,
        };
        assert_eq!(
            (of_sync.while_running, of_sync.after_running),
            (values, Load::default())
        );
    }

    #[test]
    fn 使うメモリの見積もりは_フィルターと範囲の数と値の長さで増え_捨てれば戻る() {
        let memory = MemoryTotal::default();
        let used_by = |filters: Vec<Filter>| {
            let stored = StoredQuery::new(1, Box::default(), reading(filters), None, &memory);
            let used = memory.used();
            drop(stored);
            assert_eq!(memory.used(), 0);
            used
        };
        let small = used_by(vec![Filter::default()]);
        assert!((1000..10_000).contains(&small), "{small}");
        let many = used_by(vec![Filter::default(); 10]);
        assert!(many - small >= 9 * 500, "{small} {many}");
        let pairs = Filter {
            authors: Some((0..64).map(|i| [i; 32]).collect()),
            kinds: Some((0..64).collect()),
            ..Filter::default()
        };
        assert!(used_by(vec![pairs]) >= 4096 * SOURCE_BYTES);
        let long_value = Filter {
            tags: vec![TagFilter {
                name: b't',
                values: vec![vec![b'x'; 100_000]],
            }],
            ..Filter::default()
        };
        assert!(used_by(vec![long_value]) >= 100_000);
    }
}
