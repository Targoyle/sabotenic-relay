use std::io::{self, ErrorKind};
use std::os::unix::net::UnixDatagram;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use rustls::ClientConfig;
use sabotenic_proto::{Pubkey, hex};

use crate::config::Config;
use crate::fetcher::{Counts, Fetcher, Report};
use crate::planner::{Discarded, Planner, Step};
use crate::wanted::{MAX_NOTICE_BYTES, pubkeys_in};
use crate::wanted_socket::{self, SocketFile};

const PAUSE_AFTER_FAILURE: Duration = Duration::from_secs(1);

#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error("cannot receive notices on {address}: {source}")]
    Socket { address: String, source: io::Error },
    #[error("cannot start a thread: {0}")]
    Thread(io::Error),
}

#[derive(Debug)]
pub struct Service {
    _socket_file: SocketFile,
}

#[derive(Debug)]
struct Shared {
    planner: Mutex<Planner>,
    changed: Condvar,
    started: Instant,
}

impl Service {
    pub fn start(config: &Config, tls: Arc<ClientConfig>) -> Result<Self, StartError> {
        let wanted = &config.wanted;
        let (socket_file, socket) =
            wanted_socket::bind(wanted.socket.as_path(), wanted.unix_socket_mode).map_err(
                |source| StartError::Socket {
                    address: wanted.socket.to_string(),
                    source,
                },
            )?;
        let shared = Arc::new(Shared {
            planner: Mutex::new(Planner::new(&config.limits)),
            changed: Condvar::new(),
            started: Instant::now(),
        });
        let mut fetcher = Fetcher::new(config, tls);
        let for_fetching = shared.clone();
        spawn("fetch", move || for_fetching.keep_fetching(&mut fetcher))?;
        spawn("notices", move || shared.keep_receiving(&socket))?;
        Ok(Self {
            _socket_file: socket_file,
        })
    }
}

fn spawn(name: &str, work: impl FnOnce() + Send + 'static) -> Result<(), StartError> {
    thread::Builder::new()
        .name(name.to_owned())
        .spawn(work)
        .map(drop)
        .map_err(StartError::Thread)
}

impl Shared {
    fn now(&self) -> Duration {
        self.started.elapsed()
    }

    fn planner(&self) -> MutexGuard<'_, Planner> {
        self.planner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn keep_receiving(&self, socket: &UnixDatagram) {
        let mut buffer = [0; MAX_NOTICE_BYTES + 1];
        loop {
            match socket.recv(&mut buffer) {
                Ok(length) => self.accept(buffer.get(..length).unwrap_or_default()),
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => {
                    tracing::error!(%error, "cannot receive notices");
                    thread::sleep(PAUSE_AFTER_FAILURE);
                }
            }
        }
    }

    fn accept(&self, notice: &[u8]) {
        let pubkeys: Vec<Pubkey> = match pubkeys_in(notice) {
            Ok(pubkeys) => pubkeys.collect(),
            Err(reason) => {
                tracing::debug!(%reason, "ignored a notice");
                return;
            }
        };
        let mut planner = self.planner();
        for pubkey in pubkeys {
            let admission = planner.want(self.now(), pubkey);
            tracing::debug!(
                pubkey = hex::encode(&pubkey),
                ?admission,
                "received a notice"
            );
        }
        drop(planner);
        self.changed.notify_one();
    }

    fn keep_fetching(&self, fetcher: &mut Fetcher) {
        loop {
            let (authors, discarded) = self.wait_for_request();
            let started = Instant::now();
            let report = fetcher.fetch(&authors);
            log_report(authors.len(), &report, discarded, started.elapsed());
            self.planner()
                .finish(self.now(), |pubkey| report.outcome_of(pubkey));
        }
    }

    fn wait_for_request(&self) -> (Vec<Pubkey>, Discarded) {
        let mut planner = self.planner();
        loop {
            let now = self.now();
            planner = match planner.next_step(now) {
                Step::Ask(authors) => return (authors, planner.take_discarded()),
                Step::WaitForNotice => self
                    .changed
                    .wait(planner)
                    .unwrap_or_else(PoisonError::into_inner),
                Step::WaitUntil(at) => {
                    let waited = self.changed.wait_timeout(planner, at.saturating_sub(now));
                    waited.unwrap_or_else(PoisonError::into_inner).0
                }
            };
        }
    }
}

fn log_report(authors: usize, report: &Report, discarded: Discarded, elapsed: Duration) {
    let Counts {
        found,
        missing,
        failed,
        stored,
        duplicate,
        outdated,
        refused,
        undelivered,
        failed_sources,
    } = report.counts;
    let Discarded { no_room, too_old } = discarded;
    let elapsed_ms = elapsed.as_millis();
    tracing::info!(
        authors,
        found,
        missing,
        failed,
        stored,
        duplicate,
        outdated,
        refused,
        undelivered,
        failed_sources,
        no_room,
        too_old,
        elapsed_ms,
        "asked the sources for profiles"
    );
}
