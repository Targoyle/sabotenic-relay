use std::io;
use std::sync::Arc;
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
use crate::groups::{
    GroupKeeper, KINDS_KEPT_BY_AUTHORS_REQUESTS, LiveGroups, Registry, RestoreError,
    refuse_to_expose_groups,
};
use crate::handshake::HandshakeRules;
use crate::icon::Icon;
use crate::job_queue::job_queue;
use crate::listen::{Listening, bind_alone};
use crate::membership::{Desk, DeskParts};
use crate::memory::MemoryTotal;
use crate::metrics::{Exporter, Metrics, Readings};
use crate::moderation::{Identity, Moderation, ModerationError};
use crate::policy;
use crate::publisher::{Draft, Publisher, PublisherParts};
use crate::query::{SliceLimits, run_query_thread};
use crate::read_rules::read_rules;
use crate::refused_events::RefusedEvents;
use crate::relay_key;
use crate::search::{Folder, Indexer, IndexerError, IndexerOptions, SearchIndex, has_segments};
use crate::sync::SyncRules;
use crate::worker::{Seat, Shared, run_worker};
use crate::writer::{CLEANING_BUDGET, Writer, WriterOptions};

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
    #[error(transparent)]
    Groups(#[from] RestoreError),
    #[error("cannot open the socket for sending wanted profiles: {0}")]
    WantedProfiles(io::Error),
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
    metrics_addr: Option<ListenAddress>,
    metrics: Metrics,
    inboxes: Vec<mpsc::Sender<Inbox>>,
    threads: Vec<JoinHandle<()>>,
    stop_accepting: Option<oneshot::Sender<()>>,
    stop_updating_countries: Option<std::sync::mpsc::Sender<()>>,
    stop_indexing: Option<std::sync::mpsc::Sender<()>>,
    stop_exporting: Option<oneshot::Sender<()>>,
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
        let store_options = StoreOptions {
            max_cleaning_while_writing: CLEANING_BUDGET,
            ..store_options(&config)
        };
        let store = Store::open(&config.storage.path, &store_options)?;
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
        let (metrics_addr, metrics_listener) = config
            .metrics
            .listen
            .as_ref()
            .map(|address| {
                bind_alone(address, config.metrics.unix_socket_mode).map_err(|source| {
                    StartError::Listen {
                        address: address.clone(),
                        source,
                    }
                })
            })
            .transpose()?
            .unzip();

        let (inboxes, receivers): (Vec<_>, Vec<_>) =
            (0..workers).map(|_| mpsc::channel(INBOX_MESSAGES)).unzip();
        let mut relay = Self {
            local_addr,
            metrics_addr,
            metrics: Metrics::default(),
            inboxes: inboxes.clone(),
            threads: Vec::new(),
            stop_accepting: None,
            stop_updating_countries: None,
            stop_indexing: Some(stop_indexing),
            stop_exporting: None,
            publisher: None,
        };
        let event_budget = EventBudget::new(config.storage.write_queue_bytes);
        let send_memory = MemoryTotal::default();
        let (writer_sender, incoming) = std::sync::mpsc::channel();
        let (identity, publishing) = key
            .clone()
            .map(|key| {
                let pubkey = key.pubkey();
                tracing::info!(pubkey = %hex::encode(&pubkey), "loaded the key of the relay");
                let (publisher, publishing) = Publisher::new(PublisherParts {
                    key,
                    store: store.clone(),
                    clock: Clock::of_system(),
                    event_budget: event_budget.clone(),
                    send_memory: send_memory.clone(),
                    writer: writer_sender.clone(),
                });
                (Identity { pubkey, publisher }, publishing)
            })
            .unzip();
        relay.publisher = identity
            .as_ref()
            .map(|identity: &Identity| identity.publisher.clone());
        let (groups, group_keeper) = match (key, &relay.publisher) {
            (Some(key), Some(publisher)) if config.nips.nip29 => {
                let groups = open_groups(&config, &store, &key)?;
                let keeper = GroupKeeper::new(
                    Arc::clone(&groups),
                    key,
                    publisher.for_states(),
                    send_memory.clone(),
                );
                (Some(groups), Some(keeper))
            }
            _ => {
                if !config.groups.expose_when_disabled {
                    refuse_to_expose_groups(&store, unix_now())?;
                }
                (None, None)
            }
        };
        let moderation = Arc::new(Moderation::open(&config, identity)?);
        let (membership_requests, requests) =
            config.nips.nip43.then(std::sync::mpsc::channel).unzip();
        let (queries, jobs) = job_queue(QUERY_QUEUE_JOBS);
        let shared = Arc::new(Shared {
            limits: Arc::new(config.limits.clone()),
            message_limits: policy::message_limits(&config),
            read_rules: match &groups {
                Some(groups) => read_rules(&config.nips).with_groups(Arc::clone(groups) as _),
                None => read_rules(&config.nips),
            },
            groups,
            rules: HandshakeRules::new(&config, Arc::clone(&moderation), countries, icon),
            store: store.clone(),
            search,
            admission: Admission::new(&config.limits, config.storage.write_queue_bytes),
            event_budget,
            free_space: FreeSpace::default(),
            send_memory,
            subscription_memory: MemoryTotal::default(),
            syncs: SyncRules::new(&config)?,
            refused_events: RefusedEvents::default(),
            access_log,
            #[cfg(unix)]
            wanted_profiles: crate::wanted_profiles::Notifier::open(&config.profiles)
                .map_err(StartError::WantedProfiles)?,
            membership_requests,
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
            shared.rules.moderation.rules(),
        )
        .with_groups(group_keeper.map(|keeper| keeper.having_published_all_states(unix_now())));
        if let Some(recorder) = recorder {
            relay.spawn("access-log".to_owned(), move || recorder.run())?;
        }
        relay.spawn("writer".to_owned(), move || writer.run())?;
        if let Some(publishing) = publishing {
            relay.spawn("publisher".to_owned(), move || publishing.run())?;
            moderation.announce_at_start(&store, unix_now())?;
        }
        if let Some(requests) = requests {
            let desk = Desk::new(DeskParts {
                requests,
                moderation,
                inboxes: inboxes.clone(),
                access_log: shared.access_log.clone(),
            });
            relay.spawn("membership".to_owned(), move || desk.run())?;
        }

        if let Some(indexer) = indexer {
            relay.spawn("search-index".to_owned(), move || indexer.run())?;
        }

        let slice_limits = SliceLimits {
            budget: config.storage.query_budget,
            bytes: config.storage.query_slice_bytes,
            max_effort: match config.storage.max_query_effort {
                0 => u64::MAX,
                max => max,
            },
        };
        for index in 0..config.storage.query_threads {
            let (store, jobs, inboxes) = (store.clone(), jobs.clone(), inboxes.clone());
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

        if config.metrics.are_reported() {
            let exporter = Exporter {
                readings: Readings {
                    metrics: relay.metrics.clone(),
                    store: store.clone(),
                    queries: jobs.waiting_jobs(),
                    event_budget: shared.event_budget.clone(),
                    send_memory: shared.send_memory.clone(),
                    max_send_memory: config.max_send_memory(),
                    subscription_memory: shared.subscription_memory.clone(),
                    max_subscription_memory: config.max_subscription_memory(),
                    sync_memory: Arc::clone(&shared.syncs.memory),
                    max_sync_memory: config.max_sync_memory(),
                },
                listener: metrics_listener,
                log_interval: config.metrics.log_interval(),
            };
            let (stop, stopped) = oneshot::channel();
            relay.stop_exporting = Some(stop);
            let runtime = new_runtime()?;
            relay.spawn("metrics".to_owned(), move || {
                runtime.block_on(exporter.run(stopped));
            })?;
            if let Some(listen) = &relay.metrics_addr {
                tracing::info!(%listen, "serving metrics");
            }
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

    pub fn metrics_addr(&self) -> Option<&ListenAddress> {
        self.metrics_addr.as_ref()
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
        let recorder = self.metrics.recorder();
        let run_and_count = move || {
            recorder.count_on_this_thread();
            run();
        };
        self.threads.push(
            std::thread::Builder::new()
                .name(name)
                .spawn(run_and_count)?,
        );
        Ok(())
    }

    fn stop_and_join(&mut self) -> Vec<String> {
        if let Some(stop) = self.stop_accepting.take() {
            let _ = stop.send(());
        }
        self.stop_updating_countries = None;
        self.stop_indexing = None;
        self.stop_exporting = None;
        self.publisher = None;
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
    let path = config.search_path();
    if !config.nips.nip50 {
        if has_segments(&path).unwrap_or(false) {
            tracing::warn!(path = %path.display(), "nips.nip50 is disabled and the search index left on disk may keep words of removed events; delete the folder if it is not needed");
        }
        return Ok(None);
    }
    let search = &config.search;
    let index = Arc::new(SearchIndex::new(
        search.kinds.clone(),
        search.max_candidates,
    ));
    let folder = Folder::open(&path, index.kinds())?;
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
) -> Result<Arc<LiveGroups>, RestoreError> {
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

pub(crate) fn store_options(config: &Config) -> StoreOptions {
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
    use crate::test_support::{lines_logged_by, temporary_store};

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

    #[test]
    fn 検索を無効にしてもセグメントのファイルが残っていれば_起動時に警告する() {
        let (store, dir) = temporary_store(16 * 1024 * 1024);
        let path = dir.path().join("search");
        let settings = format!("[search]\npath = '{}'\n", path.display());
        let config = Config::from_toml(&settings).unwrap();
        let logged = || {
            let (_stop, stopped) = std::sync::mpsc::channel();
            lines_logged_by(|| assert!(open_search(&config, &store, stopped).unwrap().is_none()))
        };
        assert!(logged().is_empty());

        let segment = "00000000000000000001-00000000000000000005.segment";
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join(segment), b"").unwrap();
        let lines = logged();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("nips.nip50 is disabled"), "{lines:?}");
    }
}
