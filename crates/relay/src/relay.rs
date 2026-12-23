use std::io;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use sabotenic_negentropy::FrameLimitError;
use sabotenic_proto::hex;
use sabotenic_proto::signing::SigningKey;
use sabotenic_store::{Durability as StoreDurability, Store, StoreError, StoreOptions};
use tokio::runtime::{Builder, Runtime};
use tokio::sync::{mpsc, oneshot};
use tokio::task::LocalSet;

use crate::access_log::{AccessLog, AccessLogError};
use crate::admission::Admission;
use crate::clock::{Clock, unix_now};
use crate::config::{Config, ConfigError, Durability, ListenAddress};
use crate::country_database::{CHECK_FOR_UPDATE_EVERY, LoadError};
use crate::country_rules::CountryRules;
use crate::flow::{EventBudget, Inbox};
use crate::free_space::FreeSpace;
use crate::groups::{GroupKeeper, KINDS_KEPT_BY_AUTHORS_REQUESTS, LiveGroups, Registry};
use crate::handshake::HandshakeRules;
use crate::icon::Icon;
use crate::listen::Listening;
use crate::memory::MemoryTotal;
use crate::moderation::{Moderation, ModerationError};
use crate::policy;
use crate::publisher::{Draft, Publisher, PublisherParts};
use crate::query::{SliceLimits, run_query_thread};
use crate::read_rules::read_rules;
use crate::refused_events::RefusedEvents;
use crate::relay_key;
use crate::search::{Folder, Indexer, IndexerError, IndexerOptions, SearchIndex};
use crate::sync::SyncRules;
use crate::worker::{Seat, Shared, run_worker};
use crate::writer::{Writer, WriterOptions};

const INBOX_MESSAGES: usize = 256;
const QUERY_QUEUE_JOBS: usize = 1024;
const SERIALS_PER_SEARCH_SEGMENT: u64 = 250_000;

#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    CountryDatabase(#[from] LoadError),
    #[error("cannot open the database: {0}")]
    Store(#[from] StoreError),
    #[error(transparent)]
    Search(#[from] IndexerError),
    #[error(transparent)]
    AccessLog(#[from] AccessLogError),
    #[error("cannot limit the size of sync responses: {0}")]
    Sync(#[from] FrameLimitError),
    #[error("cannot listen on {address}: {source}")]
    Listen {
        address: ListenAddress,
        source: io::Error,
    },
    #[error(transparent)]
    Moderation(#[from] ModerationError),
    #[error("cannot start a thread: {0}")]
    Thread(#[from] io::Error),
}

#[derive(Debug, thiserror::Error)]
#[error("some threads stopped unexpectedly: {names:?}")]
pub struct StopError {
    names: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the relay cannot sign events because server.secret_key_file is empty")]
pub struct NoSecretKey;

#[derive(Debug)]
pub struct Relay {
    local_addr: ListenAddress,
    inboxes: Vec<mpsc::Sender<Inbox>>,
    threads: Vec<JoinHandle<()>>,
    stop_accepting: Option<oneshot::Sender<()>>,
    stop_updating_countries: Option<std::sync::mpsc::Sender<()>>,
    stop_indexing: Option<std::sync::mpsc::Sender<()>>,
    publisher: Option<Publisher>,
}

impl Relay {
    pub fn start(config: Config) -> Result<Self, StartError> {
        config.validate()?;
        #[cfg(target_os = "linux")]
        crate::open_files::raise_limit(&config);
        let workers = config.worker_count();
        let icon = Icon::load(&config.web).map_err(ConfigError::from)?;
        let countries = CountryRules::load(&config.access)?;
        let key = relay_key::load(&config.server).map_err(ConfigError::from)?;
        let pubkey = key.as_ref().map(SigningKey::pubkey);
        let moderation = Arc::new(Moderation::open(&config, pubkey)?);
        let store = Store::open(&config.storage.path, &store_options(&config))?;
        let (stop_indexing, indexing_stopped) = std::sync::mpsc::channel();
        let (search, indexer) = open_search(&config, &store, indexing_stopped)?.unzip();
        let (access_log, recorder) = config
            .access_log
            .enabled
            .then(|| AccessLog::open(&config.access_log, Clock::of_system()))
            .transpose()?
            .unzip();
        let Listening {
            address: local_addr,
            sources,
            acceptor,
        } = Listening::bind(&config.server, workers).map_err(|source| StartError::Listen {
            address: config.server.listen.clone(),
            source,
        })?;

        let (inboxes, receivers): (Vec<_>, Vec<_>) =
            (0..workers).map(|_| mpsc::channel(INBOX_MESSAGES)).unzip();
        let mut relay = Self {
            local_addr,
            inboxes: inboxes.clone(),
            threads: Vec::new(),
            stop_accepting: None,
            stop_updating_countries: None,
            stop_indexing: Some(stop_indexing),
            publisher: None,
        };
        let (writer_sender, incoming) = std::sync::mpsc::channel();
        let (queries, jobs) = mpsc::channel(QUERY_QUEUE_JOBS);
        let event_budget = EventBudget::new(config.storage.write_queue_bytes);
        let send_memory = MemoryTotal::default();
        let publishing = key.clone().map(|key| {
            Publisher::new(PublisherParts {
                key,
                store: store.clone(),
                clock: Clock::of_system(),
                event_budget: event_budget.clone(),
                send_memory: send_memory.clone(),
                writer: writer_sender.clone(),
            })
        });
        let (publisher, publisher_thread) = publishing.unzip();
        let (groups, group_keeper) = match (key, &publisher) {
            (Some(key), Some(publisher)) if config.nips.nip29 => {
                let groups = open_groups(&config, &store, &key)?;
                let keeper = GroupKeeper::new(
                    Arc::clone(&groups),
                    key,
                    publisher.clone(),
                    send_memory.clone(),
                );
                (Some(groups), Some(keeper))
            }
            _ => (None, None),
        };
        let shared = Arc::new(Shared {
            limits: Arc::new(config.limits.clone()),
            message_limits: policy::message_limits(&config),
            read_rules: match &groups {
                Some(groups) => read_rules(&config.nips).with_groups(Arc::clone(groups) as _),
                None => read_rules(&config.nips),
            },
            groups,
            rules: HandshakeRules::new(&config, moderation, countries, icon),
            store: store.clone(),
            search,
            admission: Admission::new(&config.limits),
            event_budget,
            free_space: FreeSpace::default(),
            send_memory,
            subscription_memory: MemoryTotal::default(),
            syncs: SyncRules::new(&config)?,
            refused_events: RefusedEvents::default(),
            access_log,
            inboxes: inboxes.clone(),
            config,
        });
        let config = &shared.config;

        let writer = Writer::new(
            store.clone(),
            writer_options(config),
            incoming,
            inboxes.clone(),
            shared.free_space.clone(),
            shared.access_log.clone(),
        )
        .with_groups(group_keeper.map(|keeper| keeper.having_published_all_states(unix_now())));
        if let Some(recorder) = recorder {
            relay.spawn("access-log".to_owned(), move || recorder.run())?;
        }
        relay.spawn("writer".to_owned(), move || writer.run())?;
        if let Some(pubkey) = pubkey {
            tracing::info!(pubkey = %hex::encode(&pubkey), "loaded the key of the relay");
        }
        relay.publisher = publisher;
        if let Some(thread) = publisher_thread {
            relay.spawn("publisher".to_owned(), move || thread.run())?;
        }

        if let Some(indexer) = indexer {
            relay.spawn("search-index".to_owned(), move || indexer.run())?;
        }

        let jobs = Arc::new(Mutex::new(jobs));
        let slice_limits = SliceLimits {
            budget: config.storage.query_budget,
            bytes: config.storage.query_slice_bytes,
            max_effort: match config.storage.max_query_effort {
                0 => u64::MAX,
                max => max,
            },
        };
        for index in 0..config.storage.query_threads {
            let (store, jobs, inboxes) = (store.clone(), Arc::clone(&jobs), inboxes.clone());
            relay.spawn(format!("query-{index}"), move || {
                run_query_thread(&store, slice_limits, &jobs, &inboxes);
            })?;
        }

        if let Some(countries) = &shared.rules.countries
            && let Some(database) = countries.database()
        {
            let build_epoch = database.build_epoch();
            tracing::info!(build_epoch, "loaded the country database");
            let database = Arc::clone(database);
            let (stop, stopped) = std::sync::mpsc::channel();
            relay.stop_updating_countries = Some(stop);
            relay.spawn("countries".to_owned(), move || {
                database.keep_up_to_date(CHECK_FOR_UPDATE_EVERY, &stopped);
            })?;
        }

        warn_if_pinning_is_unavailable(config);
        for (index, (inbox, source)) in receivers.into_iter().zip(sources).enumerate() {
            let runtime = new_runtime()?;
            let seat = Seat {
                index,
                shared: Arc::clone(&shared),
                inbox,
                source,
                writer: writer_sender.clone(),
                queries: queries.clone(),
            };
            relay.spawn(format!("worker-{index}"), move || {
                #[cfg(target_os = "linux")]
                if seat.shared.config.server.pin_workers {
                    crate::affinity::pin_current_thread(index);
                }
                LocalSet::new().block_on(&runtime, run_worker(seat));
            })?;
        }

        if let Some(acceptor) = acceptor {
            let (stop, stopped) = oneshot::channel();
            relay.stop_accepting = Some(stop);
            let runtime = new_runtime()?;
            let admission = Arc::clone(&shared.admission);
            let addresses = shared.rules.addresses.clone();
            let access_log = shared.access_log.clone();
            relay.spawn("acceptor".to_owned(), move || {
                runtime.block_on(acceptor.run(admission, addresses, access_log, stopped));
            })?;
        }
        Ok(relay)
    }

    pub fn local_addr(&self) -> &ListenAddress {
        &self.local_addr
    }

    pub fn publish(&self, draft: Draft) -> Result<(), NoSecretKey> {
        self.publisher.as_ref().ok_or(NoSecretKey)?.publish(draft);
        Ok(())
    }

    pub fn stop(mut self) -> Result<(), StopError> {
        let names = self.stop_and_join();
        if names.is_empty() {
            Ok(())
        } else {
            Err(StopError { names })
        }
    }

    fn spawn(&mut self, name: String, run: impl FnOnce() + Send + 'static) -> io::Result<()> {
        self.threads
            .push(std::thread::Builder::new().name(name).spawn(run)?);
        Ok(())
    }

    fn stop_and_join(&mut self) -> Vec<String> {
        if let Some(stop) = self.stop_accepting.take() {
            let _ = stop.send(());
        }
        self.stop_updating_countries = None;
        self.stop_indexing = None;
        if let Some(publisher) = self.publisher.take() {
            publisher.stop();
        }
        for inbox in std::mem::take(&mut self.inboxes) {
            let _ = inbox.blocking_send(Inbox::Shutdown);
        }
        let mut panicked = Vec::new();
        for thread in std::mem::take(&mut self.threads) {
            let name = thread.thread().name().unwrap_or_default().to_owned();
            if thread.join().is_err() {
                panicked.push(name);
            }
        }
        panicked
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.stop_and_join();
    }
}

fn open_search(
    config: &Config,
    store: &Store,
    stop: std::sync::mpsc::Receiver<()>,
) -> Result<Option<(Arc<SearchIndex>, Indexer)>, IndexerError> {
    if !config.nips.nip50 {
        return Ok(None);
    }
    let search = &config.search;
    let index = Arc::new(SearchIndex::new(
        search.kinds.clone(),
        search.max_candidates,
    ));
    let folder = Folder::open(&config.search_path(), index.kinds())?;
    let options = IndexerOptions {
        memory_bytes: config.search_memory(),
        serials_per_segment: SERIALS_PER_SEARCH_SEGMENT,
        sync_store_first: config.storage.durability != Durability::Full,
    };
    let indexer = Indexer::new(store.clone(), Arc::clone(&index), folder, options, stop)?;
    Ok(Some((index, indexer)))
}

fn open_groups(
    config: &Config,
    store: &Store,
    key: &SigningKey,
) -> Result<Arc<LiveGroups>, StoreError> {
    let operators = config.management.admins.iter().copied();
    let settings = config.groups.clone();
    let registry = Registry::restored_from(store, settings, key.pubkey(), operators, unix_now())?;
    tracing::info!(groups = registry.count(), "restored the groups");
    Ok(Arc::new(LiveGroups::new(registry)))
}

fn new_runtime() -> io::Result<Runtime> {
    Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
}

fn store_options(config: &Config) -> StoreOptions {
    let storage = &config.storage;
    StoreOptions {
        reserved_size: config.reserved_size(),
        max_deletion_marks: storage.max_deletion_marks,
        max_vanish_marks: storage.max_vanish_marks,
        max_vanished_wraps: storage.max_vanished_wraps,
        max_readers: storage.max_readers,
        durability: match storage.durability {
            Durability::Full => StoreDurability::Full,
            Durability::NoMetaSync => StoreDurability::DeferMeta,
            Durability::NoSync => StoreDurability::None,
        },
        read_ahead: storage.read_ahead,
        apply_deletion_requests: config.nips.nip09,
        apply_expirations: config.nips.nip40,
        kinds_kept_by_authors_requests: match config.nips.nip29 {
            true => &KINDS_KEPT_BY_AUTHORS_REQUESTS,
            false => &[],
        },
        ..StoreOptions::new(config.map_size())
    }
}

fn writer_options(config: &Config) -> WriterOptions {
    WriterOptions {
        budget: config.storage.write_budget,
        commit_interval: Duration::from_millis(config.storage.commit_interval_ms),
        clean_up_interval: Duration::from_secs(config.storage.expiration_sweep_secs),
        commits_may_be_unsynced: config.storage.durability != Durability::Full,
    }
}

fn warn_if_pinning_is_unavailable(config: &Config) {
    if config.server.pin_workers && !cfg!(target_os = "linux") {
        tracing::warn!("server.pin_workers only works on Linux");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 保存の設定を_保存層の設定に反映する() {
        let options = |text: &str| store_options(&Config::from_toml(text).unwrap());
        let default = options("");
        assert_eq!(default.map_size, 1024 * 1024 * 1024);
        assert_eq!(default.durability, StoreDurability::Full);
        assert!(default.read_ahead);

        let changed =
            options("[storage]\nread_ahead = false\ndurability = \"no-sync\"\nmax_readers = 200\n");
        assert!(!changed.read_ahead);
        assert_eq!(changed.durability, StoreDurability::None);
        assert_eq!(changed.max_readers, 200);
    }
}
