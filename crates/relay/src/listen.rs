use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::io::{self, Write};
use std::net::{IpAddr, SocketAddr, TcpListener as StdListener};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use socket2::{Domain, Protocol, Socket, Type};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio::task::spawn_local;
use tokio::time::{Instant, sleep, timeout};

use crate::admission::{Admission, ConnectionPermit};
use crate::client_address::ClientAddressPolicy;
use crate::connection::serve;
use crate::handshake::{REFUSAL_FOR_SOURCE, REFUSAL_WHEN_FULL};
use crate::worker::Worker;

const BACKLOG: i32 = 1024;
const PAUSE_AFTER_ACCEPT_ERROR: Duration = Duration::from_millis(100);
const REPORT_SAME_FAILURE_EVERY: Duration = Duration::from_secs(60);
pub const REFUSALS_IN_PROGRESS_PER_LISTENER: usize = 16;
const REFUSAL_TIMEOUT: Duration = Duration::from_secs(1);
const REFUSAL_LINGER_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Port {
    Exclusive,
    #[cfg(target_os = "linux")]
    SharedByWorkers,
}

fn bind(address: SocketAddr, port: Port) -> io::Result<StdListener> {
    let socket = Socket::new(
        Domain::for_address(address),
        Type::STREAM,
        Some(Protocol::TCP),
    )?;
    #[cfg(unix)]
    socket.set_reuse_address(true)?;
    #[cfg(target_os = "linux")]
    socket.set_reuse_port(port == Port::SharedByWorkers)?;
    #[cfg(not(target_os = "linux"))]
    let Port::Exclusive = port;
    socket.set_nonblocking(true)?;
    socket.bind(&address.into())?;
    socket.listen(BACKLOG)?;
    Ok(socket.into())
}

struct Accepted {
    stream: TcpStream,
    peer: IpAddr,
    permit: ConnectionPermit,
}

struct Reception<'a> {
    listener: TcpListener,
    admission: &'a Arc<Admission>,
    addresses: &'a ClientAddressPolicy,
    room_for_refusals: Arc<Semaphore>,
    failures: FailureReports,
}

impl<'a> Reception<'a> {
    fn new(
        listener: StdListener,
        admission: &'a Arc<Admission>,
        addresses: &'a ClientAddressPolicy,
    ) -> io::Result<Self> {
        Ok(Self {
            listener: TcpListener::from_std(listener)?,
            admission,
            addresses,
            room_for_refusals: Arc::new(Semaphore::new(REFUSALS_IN_PROGRESS_PER_LISTENER)),
            failures: FailureReports::default(),
        })
    }

    async fn accept_one(&mut self) -> Option<Accepted> {
        let (stream, peer) = match self.listener.accept().await {
            Ok((stream, peer)) => (stream, peer.ip()),
            Err(error) => {
                if !is_about_one_connection(&error) {
                    let due = self.failures.due(error.raw_os_error(), Instant::now());
                    if let Some(unreported) = due {
                        tracing::error!(%error, unreported, "接続を受け付けられない");
                    }
                    sleep(PAUSE_AFTER_ACCEPT_ERROR).await;
                }
                return None;
            }
        };
        let Some(mut permit) = self.admission.enter() else {
            tracing::debug!(%peer, "全体の上限を超えた接続を断った");
            self.refuse(stream, REFUSAL_WHEN_FULL);
            return None;
        };
        if self.addresses.trusted_header(peer).is_none() && !permit.count_against(peer) {
            tracing::debug!(%peer, "接続元ごとの上限を超えた接続を断った");
            self.refuse(stream, REFUSAL_FOR_SOURCE);
            return None;
        }
        Some(Accepted {
            stream,
            peer,
            permit,
        })
    }

    fn refuse(&self, stream: TcpStream, response: &'static [u8]) {
        let Ok(room) = Arc::clone(&self.room_for_refusals).try_acquire_owned() else {
            return refuse_without_waiting(stream, response);
        };
        tokio::spawn(async move {
            let _ = timeout(REFUSAL_TIMEOUT, refuse_and_linger(stream, response)).await;
            drop(room);
        });
    }
}

#[derive(Debug, Default)]
struct FailureReports {
    last_report: HashMap<Option<i32>, FailureReport>,
}

#[derive(Debug)]
struct FailureReport {
    at: Instant,
    unreported: u64,
}

impl FailureReports {
    fn due(&mut self, code: Option<i32>, now: Instant) -> Option<u64> {
        match self.last_report.entry(code) {
            Entry::Vacant(first) => {
                first.insert(FailureReport {
                    at: now,
                    unreported: 0,
                });
                Some(0)
            }
            Entry::Occupied(mut known) => {
                let report = known.get_mut();
                if now.duration_since(report.at) < REPORT_SAME_FAILURE_EVERY {
                    report.unreported = report.unreported.saturating_add(1);
                    return None;
                }
                report.at = now;
                Some(std::mem::take(&mut report.unreported))
            }
        }
    }
}

fn is_about_one_connection(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::Interrupted
    )
}

fn refuse_without_waiting(stream: TcpStream, response: &[u8]) {
    if let Ok(mut stream) = stream.into_std() {
        let _ = stream.write(response);
    }
}

async fn refuse_and_linger(mut stream: TcpStream, response: &[u8]) -> io::Result<()> {
    stream.write_all(response).await?;
    stream.shutdown().await?;
    let mut discarded = 0;
    let mut buffer = [0; 1024];
    while discarded < REFUSAL_LINGER_BYTES {
        match stream.read(&mut buffer).await? {
            0 => break,
            len => discarded += len,
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
mod per_worker_listener {
    use super::*;

    pub fn bind_for_workers(
        address: SocketAddr,
        workers: usize,
    ) -> io::Result<(SocketAddr, Vec<ConnectionSource>)> {
        refuse_port_of_another_relay(address)?;
        let first = bind(address, Port::SharedByWorkers)?;
        let bound = first.local_addr()?;
        let mut sources = vec![ConnectionSource(first)];
        for _ in 1..workers {
            sources.push(ConnectionSource(bind(bound, Port::SharedByWorkers)?));
        }
        Ok((bound, sources))
    }

    fn refuse_port_of_another_relay(address: SocketAddr) -> io::Result<()> {
        bind(address, Port::Exclusive).map(drop)
    }

    pub struct ConnectionSource(StdListener);

    impl ConnectionSource {
        pub async fn run(self, worker: Rc<Worker>) {
            let shared = worker.shared();
            let reception = Reception::new(self.0, &shared.admission, &shared.rules.addresses);
            let mut reception = match reception {
                Ok(reception) => reception,
                Err(error) => return tracing::error!(%error, "待ち受けを始められない"),
            };
            loop {
                if let Some(Accepted {
                    stream,
                    peer,
                    permit,
                }) = reception.accept_one().await
                {
                    spawn_local(serve(Rc::clone(&worker), stream, peer, permit));
                }
            }
        }
    }
}

#[cfg(target_os = "linux")]
pub use per_worker_listener::{ConnectionSource, bind_for_workers};

#[cfg(not(target_os = "linux"))]
mod shared_listener {
    use std::net::TcpStream as StdStream;

    use tokio::sync::{mpsc, oneshot};

    use super::*;

    const HANDOVER_QUEUE: usize = 64;

    struct HandedOver {
        stream: StdStream,
        peer: IpAddr,
        permit: ConnectionPermit,
    }

    pub struct ConnectionSource(mpsc::Receiver<HandedOver>);

    impl ConnectionSource {
        pub async fn run(mut self, worker: Rc<Worker>) {
            while let Some(HandedOver {
                stream,
                peer,
                permit,
            }) = self.0.recv().await
            {
                match TcpStream::from_std(stream) {
                    Ok(stream) => {
                        spawn_local(serve(Rc::clone(&worker), stream, peer, permit));
                    }
                    Err(error) => tracing::error!(%error, "受け付けた接続を扱えない"),
                }
            }
        }
    }

    pub struct Acceptor {
        listener: StdListener,
        workers: Vec<mpsc::Sender<HandedOver>>,
    }

    pub fn bind_for_workers(
        address: SocketAddr,
        workers: usize,
    ) -> io::Result<(SocketAddr, Vec<ConnectionSource>, Acceptor)> {
        let listener = bind(address, Port::Exclusive)?;
        let bound = listener.local_addr()?;
        let (senders, sources) = (0..workers)
            .map(|_| {
                let (sender, receiver) = mpsc::channel(HANDOVER_QUEUE);
                (sender, ConnectionSource(receiver))
            })
            .unzip();
        let acceptor = Acceptor {
            listener,
            workers: senders,
        };
        Ok((bound, sources, acceptor))
    }

    impl Acceptor {
        pub async fn run(
            self,
            admission: Arc<Admission>,
            addresses: ClientAddressPolicy,
            stop: oneshot::Receiver<()>,
        ) {
            let mut reception = match Reception::new(self.listener, &admission, &addresses) {
                Ok(reception) => reception,
                Err(error) => return tracing::error!(%error, "待ち受けを始められない"),
            };
            let hand_out_in_turn = async {
                for worker in self.workers.iter().cycle() {
                    let accepted = loop {
                        if let Some(accepted) = reception.accept_one().await {
                            break accepted;
                        }
                    };
                    hand_over(worker, accepted);
                }
            };
            tokio::select! {
                _ = stop => {}
                () = hand_out_in_turn => {}
            }
        }
    }

    fn hand_over(worker: &mpsc::Sender<HandedOver>, accepted: Accepted) {
        let Accepted {
            stream,
            peer,
            permit,
        } = accepted;
        match stream.into_std() {
            Ok(stream) => {
                let handed_over = HandedOver {
                    stream,
                    peer,
                    permit,
                };
                if worker.try_send(handed_over).is_err() {
                    tracing::warn!("ワーカーが受け取れないので、接続を断った");
                }
            }
            Err(error) => tracing::error!(%error, "受け付けた接続をワーカーへ渡せない"),
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub use shared_listener::{ConnectionSource, bind_for_workers};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 同じ失敗が続く間は_決めた間隔で_省いた数と一緒に報告する() {
        const TOO_MANY_OPEN_FILES: Option<i32> = Some(24);
        const OUT_OF_MEMORY: Option<i32> = Some(12);
        let mut failures = FailureReports::default();
        let start = Instant::now();
        assert_eq!(failures.due(TOO_MANY_OPEN_FILES, start), Some(0));
        for i in 1..600 {
            let now = start + PAUSE_AFTER_ACCEPT_ERROR * i;
            assert_eq!(failures.due(TOO_MANY_OPEN_FILES, now), None, "{i}");
        }
        assert_eq!(failures.due(OUT_OF_MEMORY, start), Some(0));
        let later = start + REPORT_SAME_FAILURE_EVERY;
        assert_eq!(failures.due(TOO_MANY_OPEN_FILES, later), Some(599));
        assert_eq!(failures.due(TOO_MANY_OPEN_FILES, later), None);
        assert_eq!(failures.due(OUT_OF_MEMORY, later), Some(0));
    }
}
