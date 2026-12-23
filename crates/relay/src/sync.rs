use std::ops::ControlFlow;
use std::sync::Arc;
use std::time::Duration;

use sabotenic_negentropy::{
    AddError, FrameLimit, FrameLimitError, ItemSet, ItemSetBuilder, Server,
};
use sabotenic_proto::{EventView, RelayMessage, SubscriptionId};
use sabotenic_store::{Progress, Query, Record, Store, StoreError};
use sabotenic_ws::{OpCode, encode_header};

use crate::config::Config;
use crate::metrics::SyncRefusalReason;
use crate::sync_memory::{MemoryFull, SyncMemory, SyncMemoryLimits, SyncShare};

#[derive(Debug)]
pub struct SyncRules {
    pub max_records: usize,
    pub max_per_connection: usize,
    pub frame_limit: FrameLimit,
    pub idle_timeout: Duration,
    pub memory: Arc<SyncMemory>,
}

impl SyncRules {
    pub fn new(config: &Config) -> Result<Self, FrameLimitError> {
        let sync = &config.sync;
        Ok(Self {
            max_records: sync.max_records,
            max_per_connection: sync.max_syncs_per_connection,
            frame_limit: FrameLimit::new(sync.max_response_bytes)?,
            idle_timeout: Duration::from_secs(sync.idle_timeout_secs),
            memory: SyncMemory::new(SyncMemoryLimits {
                total: config.max_sync_memory(),
                per_source: config.max_sync_memory_per_ip(),
                sums_up_ipv6_networks: config.limits.sums_up_ipv6_networks(),
            }),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub reason: SyncRefusalReason,
    message: String,
    max_records: Option<u64>,
}

impl From<MemoryFull> for Refusal {
    fn from(full: MemoryFull) -> Self {
        match full {
            MemoryFull::OfRelay => Self::new(
                SyncRefusalReason::MemoryFull,
                "error: open syncs on this relay use too much memory",
            ),
            MemoryFull::OfSource => Self::new(
                SyncRefusalReason::SourceMemoryFull,
                "error: open syncs from your address or IPv6 /48 network use too much memory",
            ),
        }
    }
}

impl Refusal {
    pub fn new(reason: SyncRefusalReason, message: impl Into<String>) -> Self {
        Self {
            reason,
            message: message.into(),
            max_records: None,
        }
    }

    fn too_many_records(max: usize) -> Self {
        Self {
            max_records: u64::try_from(max).ok(),
            ..Self::new(
                SyncRefusalReason::TooManyRecords,
                "blocked: this query is too big",
            )
        }
    }

    pub fn as_reply_to<'a>(&'a self, id: &'a str) -> RelayMessage<'a> {
        RelayMessage::NegErr {
            subscription_id: id,
            message: &self.message,
            max_records: self.max_records,
        }
    }
}

enum Stop {
    Refused(Refusal),
    Broken(StoreError),
}

impl<T: Into<Refusal>> From<T> for Stop {
    fn from(refusal: T) -> Self {
        Self::Refused(refusal.into())
    }
}

#[derive(Debug)]
enum Stage {
    Collecting { query: Query, items: ItemSetBuilder },
    Open(ItemSet),
    Refused,
}

#[derive(Debug)]
pub struct SyncJob {
    pub serial: u64,
    id: SubscriptionId,
    message: Vec<u8>,
    stage: Stage,
    query_bytes: usize,
    frame_limit: FrameLimit,
    memory: SyncShare,
    refused_for: Option<SyncRefusalReason>,
}

impl SyncJob {
    pub fn new(
        serial: u64,
        id: SubscriptionId,
        query_bytes: usize,
        query: Query,
        rules: &SyncRules,
        memory: SyncShare,
    ) -> Self {
        Self {
            serial,
            id,
            message: Vec::new(),
            stage: Stage::Collecting {
                query,
                items: ItemSetBuilder::new(rules.max_records),
            },
            query_bytes,
            frame_limit: rules.frame_limit,
            memory,
            refused_for: None,
        }
    }

    pub fn receive(&mut self, message: Vec<u8>) -> Result<(), MemoryFull> {
        self.message = message;
        self.count_memory()
    }

    pub fn refused_for(&self) -> Option<SyncRefusalReason> {
        self.refused_for
    }

    pub fn effort(&self) -> u64 {
        match &self.stage {
            Stage::Collecting { query, .. } if !query.is_done() => query.effort(),
            _ => 0,
        }
    }

    pub fn advance(
        &mut self,
        store: &Store,
        budget: usize,
        frames: &mut Vec<u8>,
    ) -> Result<Progress, StoreError> {
        match self.step(store, budget) {
            Ok(None) => return Ok(Progress::More),
            Ok(Some(response)) => write_frame(
                RelayMessage::NegMsg {
                    subscription_id: self.id.as_str(),
                    message: &response,
                },
                frames,
            ),
            Err(Stop::Refused(refusal)) => {
                self.stage = Stage::Refused;
                self.refused_for = Some(refusal.reason);
                write_frame(refusal.as_reply_to(self.id.as_str()), frames);
            }
            Err(Stop::Broken(error)) => return Err(error),
        }
        Ok(Progress::Done)
    }

    fn step(&mut self, store: &Store, budget: usize) -> Result<Option<Vec<u8>>, Stop> {
        if let Stage::Collecting { query, items } = &mut self.stage
            && !query.is_done()
        {
            collect(store, budget, query, items)?;
            self.count_memory()?;
            return Ok(None);
        }
        self.respond().map(Some)
    }

    fn respond(&mut self) -> Result<Vec<u8>, Stop> {
        let items = match std::mem::replace(&mut self.stage, Stage::Refused) {
            Stage::Collecting { items, .. } => {
                self.query_bytes = 0;
                items.build()
            }
            Stage::Open(items) => items,
            Stage::Refused => {
                let closed = "error: this sync is closed";
                return Err(Refusal::new(SyncRefusalReason::NotOpen, closed).into());
            }
        };
        let message = std::mem::take(&mut self.message);
        let response = Server::new(&items, self.frame_limit)
            .respond(&message)
            .map_err(|error| {
                Refusal::new(SyncRefusalReason::Malformed, format!("invalid: {error}"))
            })?;
        self.stage = Stage::Open(items);
        self.count_memory()?;
        Ok(response)
    }

    fn count_memory(&mut self) -> Result<(), MemoryFull> {
        let items = match &self.stage {
            Stage::Collecting { items, .. } => items.memory_usage(),
            Stage::Open(items) => items.memory_usage(),
            Stage::Refused => 0,
        };
        self.memory
            .resize(self.query_bytes + self.message.capacity() + items)
    }
}

fn collect(
    store: &Store,
    budget: usize,
    query: &mut Query,
    items: &mut ItemSetBuilder,
) -> Result<(), Stop> {
    let mut refusal = None;
    let on_event = |record: &Record<'_>| match items.add(record.created_at(), *record.id()) {
        Ok(()) | Err(AddError::ReservedTimestamp(_)) => ControlFlow::Continue(()),
        Err(AddError::Full { max }) => {
            refusal = Some(Refusal::too_many_records(max));
            ControlFlow::Break(())
        }
    };
    store
        .query_step(query, budget, on_event)
        .map_err(Stop::Broken)?;
    refusal.map_or(Ok(()), |refusal| Err(Stop::Refused(refusal)))
}

fn write_frame(message: RelayMessage<'_>, frames: &mut Vec<u8>) {
    let mut text = Vec::new();
    message.write_to(&mut text);
    let header = encode_header(OpCode::Text, text.len(), true);
    frames.reserve_exact(header.len() + text.len());
    frames.extend_from_slice(&header);
    frames.extend_from_slice(&text);
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::net::IpAddr;

    use sabotenic_negentropy::{Client, Id};
    use sabotenic_proto::signing::SigningKey;
    use sabotenic_proto::{Filter, KIND_VANISH};
    use sabotenic_store::{WriteItem, WriteOutcome};
    use sabotenic_ws::{Decoder, DecoderConfig, Message, Role};
    use serde_json::{Value, json};

    use super::*;
    use crate::test_support::{TemporaryDir, temporary_store};

    const NOW: u64 = 1_000_000;

    fn store_with(times: impl IntoIterator<Item = u64>) -> (Store, TemporaryDir, BTreeSet<Id>) {
        let (store, dir) = temporary_store(8 << 20);
        let key = SigningKey::from_seed(1);
        let events: Vec<_> = times
            .into_iter()
            .map(|created_at| {
                let event = key.sign_event(created_at, 1, vec![], "x".repeat(5_000));
                let mut json = Vec::new();
                event.write_json(&mut json);
                (event, json)
            })
            .collect();
        let items = events.iter().map(|(event, json)| (event, &json[..]));
        let written = store.write_batch(items, NOW, usize::MAX).unwrap();
        assert_eq!(written.outcomes.len(), events.len());
        let ids = events.iter().map(|(event, _)| event.id).collect();
        (store, dir, ids)
    }

    fn rules(adjust: impl FnOnce(&mut crate::config::Sync)) -> SyncRules {
        let mut config = Config::default();
        adjust(&mut config.sync);
        SyncRules::new(&config).unwrap()
    }

    fn job(rules: &SyncRules, message: Vec<u8>) -> SyncJob {
        let id = SubscriptionId::new("s").unwrap();
        let query = Query::new(vec![Filter::default()], NOW);
        let source = "192.0.2.1".parse::<IpAddr>().unwrap().into();
        let mut job = SyncJob::new(7, id, 100, query, rules, rules.memory.share_for(source));
        job.receive(message).unwrap();
        job
    }

    fn run(store: &Store, job: &mut SyncJob, budget: usize) -> (Value, usize) {
        let mut frames = Vec::new();
        let mut slices = 1;
        while job.advance(store, budget, &mut frames).unwrap() == Progress::More {
            assert!(frames.is_empty());
            slices += 1;
        }
        let mut decoder = Decoder::new(DecoderConfig {
            role: Role::Client,
            ..DecoderConfig::default()
        });
        let mut rest = &mut frames[..];
        let reply = match decoder.decode(&mut rest).unwrap() {
            Some(Message::Text(text)) => serde_json::from_str(text).unwrap(),
            other => panic!("テキストのはず: {other:?}"),
        };
        assert!(rest.is_empty());
        (reply, slices)
    }

    fn nothing() -> ItemSet {
        ItemSetBuilder::new(0).build()
    }

    fn needed(own: &ItemSet, reply: &Value) -> BTreeSet<Id> {
        assert_eq!((&reply[0], &reply[1]), (&json!("NEG-MSG"), &json!("s")));
        let hex = reply[2].as_str().unwrap();
        let message = sabotenic_proto::hex::decode_either_case(hex.as_bytes()).unwrap();
        let limit = FrameLimit::new(60_000).unwrap();
        let reconciled = Client::new(own, limit).reconcile(&message).unwrap();
        assert_eq!(reconciled.next_message, None);
        reconciled.need.into_iter().collect()
    }

    fn first_message(own: &ItemSet) -> Vec<u8> {
        Client::new(own, FrameLimit::new(60_000).unwrap()).initiate()
    }

    #[test]
    fn 集合をスライスに分けて集め_構築後は_1_スライスで何度でも応答する() {
        let (store, _dir, ids) = store_with(1..=30);
        let own = nothing();
        for budget in [6, usize::MAX] {
            let rules = rules(|_| {});
            let mut job = job(&rules, first_message(&own));
            let (reply, slices) = run(&store, &mut job, budget);
            assert_eq!(needed(&own, &reply), ids);
            assert!(if budget == 6 {
                slices > 10
            } else {
                slices == 2
            });
            assert_eq!(job.refused_for(), None);
            for _ in 0..2 {
                job.receive(first_message(&own)).unwrap();
                let (reply, slices) = run(&store, &mut job, budget);
                assert_eq!((needed(&own, &reply), slices), (ids.clone(), 1));
            }
            job.receive(vec![0]).unwrap();
            let (reply, _) = run(&store, &mut job, budget);
            assert_eq!(reply[0], "NEG-ERR");
            assert!(reply[2].as_str().unwrap().starts_with("invalid: "));
            assert_eq!(job.refused_for(), Some(SyncRefusalReason::Malformed));
        }
    }

    #[test]
    fn 消去の途中のイベントを集合に含めない() {
        let (store, _dir, ids) = store_with(1..=30);
        let ask = SigningKey::from_seed(1).sign_event(20, KIND_VANISH, vec![], "");
        let mut json = Vec::new();
        ask.write_json(&mut json);
        let written = store.write_batch([WriteItem::vanish_request(&ask, &json)], NOW, 1);
        assert_eq!(written.unwrap().outcomes, [WriteOutcome::Stored]);
        assert_eq!(store.stats().unwrap().vanishing, 1);

        let own = nothing();
        let (reply, _) = run(&store, &mut job(&rules(|_| {}), first_message(&own)), 100);
        let needed = needed(&own, &reply);
        assert_eq!(needed.len(), 11);
        assert!(needed.contains(&ask.id));
        assert_eq!(needed.intersection(&ids).count(), 10);
    }

    #[test]
    fn 予約された時刻のイベントを読み飛ばす() {
        let (store, _dir, ids) = store_with([5, u64::MAX, u64::MAX - 1]);
        let own = nothing();
        let (reply, _) = run(&store, &mut job(&rules(|_| {}), first_message(&own)), 100);
        let needed = needed(&own, &reply);
        assert_eq!(needed.len(), 2);
        assert!(needed.is_subset(&ids));
    }

    #[test]
    fn 件数が上限を超えたところで打ち切り_最大件数を返す() {
        let (store, _dir, _) = store_with(1..=30);
        for max_records in [29, 30] {
            let rules = rules(|sync| sync.max_records = max_records);
            let mut job = job(&rules, first_message(&nothing()));
            let (reply, _) = run(&store, &mut job, 8);
            let too_many = (max_records == 29).then_some(SyncRefusalReason::TooManyRecords);
            assert_eq!(job.refused_for(), too_many);
            if max_records == 29 {
                let expected = json!(["NEG-ERR", "s", "blocked: this query is too big", 29]);
                assert_eq!(reply, expected);
            }
        }
    }

    #[test]
    fn 計上するメモリは_集合と受信したメッセージの分だけ増減する() {
        let (store, _dir, _) = store_with(1..=200);
        let rules = rules(|_| {});
        let used = || rules.memory.used();
        let mut job = job(&rules, first_message(&nothing()));
        let before = used();
        assert!((100..300).contains(&before), "{before}");
        let mut frames = Vec::new();
        assert_eq!(
            job.advance(&store, 300, &mut frames).unwrap(),
            Progress::More
        );
        let while_collecting = used();
        assert!(while_collecting > 64 * 36, "{while_collecting}");
        run(&store, &mut job, 300);
        let open = used();
        assert!((200 * 36..200 * 36 + 500).contains(&open), "{open}");
        job.receive(vec![0x61; 10_000]).unwrap();
        assert!(used() >= open + 10_000);
        drop(job);
        assert_eq!(used(), 0);
    }

    #[test]
    fn メモリの上限に達した同期だけを拒否する() {
        let (store, _dir, _) = store_with(1..=200);
        let rules = SyncRules {
            memory: SyncMemory::new(SyncMemoryLimits {
                total: 40_000,
                per_source: 15_000,
                sums_up_ipv6_networks: true,
            }),
            ..rules(|_| {})
        };
        let mut first = job(&rules, first_message(&nothing()));
        assert_eq!(run(&store, &mut first, 100).0[0], "NEG-MSG");
        let mut second = job(&rules, first_message(&nothing()));
        let refused = json!([
            "NEG-ERR",
            "s",
            "error: open syncs from your address or IPv6 /48 network use too much memory"
        ]);
        assert_eq!(run(&store, &mut second, 100).0, refused);
        first.receive(first_message(&nothing())).unwrap();
        assert_eq!(run(&store, &mut first, 100).0[0], "NEG-MSG");
        drop((first, second));
        assert_eq!(rules.memory.used(), 0);
    }

    #[test]
    fn コストは_集合を集めている間だけ数える() {
        let (store, _dir, _) = store_with(1..=30);
        let mut job = job(&rules(|_| {}), first_message(&nothing()));
        let mut frames = Vec::new();
        assert_eq!(
            job.advance(&store, 20, &mut frames).unwrap(),
            Progress::More
        );
        assert!(job.effort() >= 20);
        run(&store, &mut job, usize::MAX);
        assert_eq!(job.effort(), 0);
    }
}
