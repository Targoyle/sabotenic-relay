use std::io;
use std::net::{SocketAddr, TcpListener as StdTcpListener};
#[cfg(unix)]
use std::os::unix::net::UnixListener as StdUnixListener;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use socket2::{Domain, Protocol, Socket, Type};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
#[cfg(unix)]
use tokio::net::UnixListener;
use tokio::sync::{Semaphore, mpsc, oneshot};
use tokio::task::spawn_local;
use tokio::time::{Instant, sleep, timeout};

use crate::access_log::AccessLog;
use crate::admission::{Admission, ConnectionPermit};
use crate::client_address::{ClientAddressPolicy, Source};
use crate::config::{ListenAddress, Server, SocketMode};
use crate::connection::{finish_writing, serve};
use crate::handshake::{REFUSAL_FOR_SOURCE, REFUSAL_WHEN_FULL, Visit, status_of};
use crate::metrics::{self, ConnectionRefusal};
use crate::repeated::RepeatedReports;
use crate::stream::{DetachedStream, Stream};
#[cfg(unix)]
use crate::unix_socket::{self, SocketFile};
use crate::worker::Worker;

const BACKLOG: i32 = 1024;
const PAUSE_AFTER_ACCEPT_ERROR: Duration = Duration::from_millis(100);
pub const REFUSALS_IN_PROGRESS_PER_LISTENER: usize = 16;
const REFUSAL_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Port {
    Exclusive,
    #[cfg(target_os = "linux")]
    SharedByWorkers,
}

fn bind_port(address: SocketAddr, port: Port) -> io::Result<StdTcpListener> {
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

#[derive(Debug)]
pub enum BoundListener {
    Tcp(StdTcpListener),
    #[cfg(unix)]
    Unix {
        file: SocketFile,
        listener: StdUnixListener,
    },
}

pub enum Listener {
    Tcp(TcpListener),
    #[cfg(unix)]
    Unix {
        _file_removed_before_closing: SocketFile,
        listener: UnixListener,
    },
}

impl TryFrom<BoundListener> for Listener {
    type Error = io::Error;

    fn try_from(bound: BoundListener) -> io::Result<Self> {
        Ok(match bound {
            BoundListener::Tcp(listener) => Self::Tcp(TcpListener::from_std(listener)?),
            #[cfg(unix)]
            BoundListener::Unix { file, listener } => Self::Unix {
                _file_removed_before_closing: file,
                listener: UnixListener::from_std(listener)?,
            },
        })
    }
}

impl Listener {
    pub async fn accept(&self) -> io::Result<(Stream, Source)> {
        match self {
            Self::Tcp(listener) => {
                let (stream, peer) = listener.accept().await?;
                Ok((Stream::Tcp(stream), peer.ip().into()))
            }
            #[cfg(unix)]
            Self::Unix { listener, .. } => {
                let (stream, _) = listener.accept().await?;
                Ok((Stream::Unix(stream), Source::UnixSocket))
            }
        }
    }
}

struct Accepted {
    stream: Stream,
    peer: Source,
    permit: ConnectionPermit,
}

struct Reception<'a> {
    listener: Listener,
    admission: &'a Arc<Admission>,
    addresses: &'a ClientAddressPolicy,
    access_log: Option<&'a AccessLog>,
    room_for_refusals: Arc<Semaphore>,
    failures: RepeatedReports<Option<i32>>,
}

impl<'a> Reception<'a> {
    fn new(
        listener: BoundListener,
        admission: &'a Arc<Admission>,
        addresses: &'a ClientAddressPolicy,
        access_log: Option<&'a AccessLog>,
    ) -> io::Result<Self> {
        Ok(Self {
            listener: listener.try_into()?,
            admission,
            addresses,
            access_log,
            room_for_refusals: Arc::new(Semaphore::new(REFUSALS_IN_PROGRESS_PER_LISTENER)),
            failures: RepeatedReports::default(),
        })
    }

    async fn accept_one(&mut self) -> Option<Accepted> {
        let (stream, peer) = match self.listener.accept().await {
            Ok(accepted) => accepted,
            Err(error) => {
                if !is_about_one_connection(&error) {
                    let due = self.failures.due(error.raw_os_error(), Instant::now());
                    if let Some(unreported) = due {
                        tracing::error!(%error, unreported, "cannot accept connections");
                    }
                    sleep(PAUSE_AFTER_ACCEPT_ERROR).await;
                }
                return None;
            }
        };
        metrics::count_accepted_connection();
        let Some(mut permit) = self.admission.enter() else {
            tracing::debug!(%peer, "refused a connection over the total limit");
            self.refuse(
                stream,
                peer,
                ConnectionRefusal::RelayFull,
                REFUSAL_WHEN_FULL,
            );
            return None;
        };
        if self.addresses.trusted_header(peer).is_none() && !permit.count_against(peer) {
            tracing::debug!(%peer, "refused a connection over the per-source limit");
            self.refuse(
                stream,
                peer,
                ConnectionRefusal::SourceFull,
                REFUSAL_FOR_SOURCE,
            );
            return None;
        }
        Some(Accepted {
            stream,
            peer,
            permit,
        })
    }

    fn refuse(
        &self,
        stream: Stream,
        peer: Source,
        reason: ConnectionRefusal,
        response: &'static [u8],
    ) {
        metrics::count_refused_connection(reason);
        metrics::count_http_response(status_of(response));
        if let Some(log) = self.access_log
            && let Some(status) = status_of(response)
        {
            log.answered(&Visit::without_request(peer), status);
        }
        let Ok(room) = Arc::clone(&self.room_for_refusals).try_acquire_owned() else {
            return refuse_without_waiting(stream, response);
        };
        tokio::spawn(async move {
            let _ = timeout(REFUSAL_TIMEOUT, refuse(stream, response)).await;
            drop(room);
        });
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

fn refuse_without_waiting(stream: Stream, response: &[u8]) {
    if let Ok(mut stream) = stream.detach() {
        let _ = stream.write_once(response);
    }
}

async fn refuse(mut stream: Stream, response: &[u8]) {
    if stream.write_all(response).await.is_ok() {
        finish_writing(stream).await;
    }
}

pub fn bind_alone(
    address: &ListenAddress,
    unix_socket_mode: SocketMode,
) -> io::Result<(ListenAddress, BoundListener)> {
    match address {
        ListenAddress::Tcp(address) => {
            let listener = bind_port(*address, Port::Exclusive)?;
            let bound = listener.local_addr()?;
            Ok((ListenAddress::Tcp(bound), BoundListener::Tcp(listener)))
        }
        ListenAddress::Unix(path) => bind_unix_socket(path, unix_socket_mode),
    }
}

#[cfg(unix)]
fn bind_unix_socket(path: &Path, mode: SocketMode) -> io::Result<(ListenAddress, BoundListener)> {
    let (file, listener) = unix_socket::bind(path, mode)?;
    let address = ListenAddress::Unix(path.to_owned());
    Ok((address, BoundListener::Unix { file, listener }))
}

#[cfg(not(unix))]
fn bind_unix_socket(_: &Path, _: SocketMode) -> io::Result<(ListenAddress, BoundListener)> {
    Err(io::ErrorKind::Unsupported.into())
}

#[derive(Debug)]
pub struct Listening {
    pub address: ListenAddress,
    pub sources: Vec<ConnectionSource>,
    pub acceptor: Option<Acceptor>,
}

impl Listening {
    pub fn bind(server: &Server, workers: usize) -> io::Result<Self> {
        match &server.listen {
            ListenAddress::Tcp(address) => Self::on_port(*address, workers),
            ListenAddress::Unix(path) => {
                Self::on_unix_socket(path, server.unix_socket_mode, workers)
            }
        }
    }

    #[cfg(target_os = "linux")]
    fn on_port(address: SocketAddr, workers: usize) -> io::Result<Self> {
        refuse_port_of_another_relay(address)?;
        let first = bind_port(address, Port::SharedByWorkers)?;
        let bound = first.local_addr()?;
        let mut listeners = vec![first];
        for _ in 1..workers {
            listeners.push(bind_port(bound, Port::SharedByWorkers)?);
        }
        Ok(Self {
            address: ListenAddress::Tcp(bound),
            sources: listeners
                .into_iter()
                .map(|listener| ConnectionSource::OwnListener(BoundListener::Tcp(listener)))
                .collect(),
            acceptor: None,
        })
    }

    #[cfg(not(target_os = "linux"))]
    fn on_port(address: SocketAddr, workers: usize) -> io::Result<Self> {
        let listener = bind_port(address, Port::Exclusive)?;
        let bound = listener.local_addr()?;
        Ok(Self::through_acceptor(
            ListenAddress::Tcp(bound),
            BoundListener::Tcp(listener),
            workers,
        ))
    }

    #[cfg(unix)]
    fn on_unix_socket(path: &Path, mode: SocketMode, workers: usize) -> io::Result<Self> {
        let (file, listener) = unix_socket::bind(path, mode)?;
        Ok(Self::through_acceptor(
            ListenAddress::Unix(path.to_owned()),
            BoundListener::Unix { file, listener },
            workers,
        ))
    }

    #[cfg(not(unix))]
    fn on_unix_socket(_: &Path, _: SocketMode, _: usize) -> io::Result<Self> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn through_acceptor(address: ListenAddress, listener: BoundListener, workers: usize) -> Self {
        let (workers, sources) = (0..workers)
            .map(|_| {
                let (sender, receiver) = mpsc::unbounded_channel();
                let worker = Destination {
                    sender,
                    place: Place::default(),
                };
                (worker, ConnectionSource::Acceptor(receiver))
            })
            .unzip();
        let destinations = Destinations {
            workers,
            next_in_turn: 0,
        };
        Self {
            address,
            sources,
            acceptor: Some(Acceptor {
                listener,
                destinations,
            }),
        }
    }
}

#[cfg(target_os = "linux")]
fn refuse_port_of_another_relay(address: SocketAddr) -> io::Result<()> {
    bind_port(address, Port::Exclusive).map(drop)
}

#[derive(Debug)]
pub enum ConnectionSource {
    #[cfg(target_os = "linux")]
    OwnListener(BoundListener),
    Acceptor(mpsc::UnboundedReceiver<HandedOver>),
}

impl ConnectionSource {
    pub async fn run(self, worker: Rc<Worker>) {
        match self {
            #[cfg(target_os = "linux")]
            Self::OwnListener(listener) => accept_for(&worker, listener).await,
            Self::Acceptor(handed_over) => take_over_for(&worker, handed_over).await,
        }
    }
}

#[cfg(target_os = "linux")]
async fn accept_for(worker: &Rc<Worker>, listener: BoundListener) {
    let shared = worker.shared();
    let reception = Reception::new(
        listener,
        &shared.admission,
        &shared.rules.addresses,
        shared.access_log.as_ref(),
    );
    let mut reception = match reception {
        Ok(reception) => reception,
        Err(error) => return tracing::error!(%error, "cannot start listening"),
    };
    loop {
        if let Some(Accepted {
            stream,
            peer,
            permit,
        }) = reception.accept_one().await
        {
            spawn_local(serve(Rc::clone(worker), stream, peer, permit));
        }
    }
}

async fn take_over_for(worker: &Rc<Worker>, mut handed_over: mpsc::UnboundedReceiver<HandedOver>) {
    while let Some(HandedOver {
        stream,
        peer,
        permit,
        place,
    }) = handed_over.recv().await
    {
        match stream.attach() {
            Ok(stream) => {
                spawn_local(serve_in_place(
                    Rc::clone(worker),
                    stream,
                    peer,
                    permit,
                    place,
                ));
            }
            Err(error) => tracing::error!(%error, "cannot handle an accepted connection"),
        }
    }
}

async fn serve_in_place(
    worker: Rc<Worker>,
    stream: Stream,
    peer: Source,
    permit: ConnectionPermit,
    _place: Place,
) {
    serve(worker, stream, peer, permit).await;
}

#[derive(Debug)]
pub struct HandedOver {
    stream: DetachedStream,
    peer: Source,
    permit: ConnectionPermit,
    place: Place,
}

#[derive(Debug, Clone, Default)]
struct Place(Arc<()>);

impl Place {
    fn taken(&self) -> usize {
        Arc::strong_count(&self.0) - 1
    }
}

#[derive(Debug)]
struct Destination {
    sender: mpsc::UnboundedSender<HandedOver>,
    place: Place,
}

#[derive(Debug)]
struct Destinations {
    workers: Vec<Destination>,
    next_in_turn: usize,
}

impl Destinations {
    fn least_busy(&mut self) -> Option<&Destination> {
        let (index, chosen) = self
            .workers
            .iter()
            .enumerate()
            .cycle()
            .skip(self.next_in_turn)
            .take(self.workers.len())
            .min_by_key(|(_, worker)| worker.place.taken())?;
        self.next_in_turn = index + 1;
        Some(chosen)
    }

    fn hand_over(&mut self, accepted: Accepted) {
        let Accepted {
            stream,
            peer,
            permit,
        } = accepted;
        let stream = match stream.detach() {
            Ok(stream) => stream,
            Err(error) => {
                return tracing::error!(%error, "cannot hand an accepted connection to a worker");
            }
        };
        let Some(worker) = self.least_busy() else {
            return;
        };
        let handed_over = HandedOver {
            stream,
            peer,
            permit,
            place: worker.place.clone(),
        };
        if worker.sender.send(handed_over).is_err() {
            tracing::debug!(%peer, "refused a connection because the worker has stopped");
        }
    }
}

#[derive(Debug)]
pub struct Acceptor {
    listener: BoundListener,
    destinations: Destinations,
}

impl Acceptor {
    pub async fn run(
        mut self,
        admission: Arc<Admission>,
        addresses: ClientAddressPolicy,
        access_log: Option<AccessLog>,
        stop: oneshot::Receiver<()>,
    ) {
        let reception = Reception::new(self.listener, &admission, &addresses, access_log.as_ref());
        let mut reception = match reception {
            Ok(reception) => reception,
            Err(error) => return tracing::error!(%error, "cannot start listening"),
        };
        let hand_out = async {
            loop {
                if let Some(accepted) = reception.accept_one().await {
                    self.destinations.hand_over(accepted);
                }
            }
        };
        tokio::select! {
            _ = stop => {}
            () = hand_out => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 接続は_いちばん少ないワーカーへ渡し_同じ数なら順に回す() {
        let workers = (0..3)
            .map(|_| Destination {
                sender: mpsc::unbounded_channel().0,
                place: Place::default(),
            })
            .collect();
        let mut destinations = Destinations {
            workers,
            next_in_turn: 0,
        };
        let mut open: Vec<Vec<Place>> = vec![Vec::new(); 3];
        let mut accept = |open: &mut Vec<Vec<Place>>| {
            let place = destinations.least_busy().unwrap().place.clone();
            let index = destinations.next_in_turn - 1;
            open[index].push(place);
            index
        };
        let accepted: Vec<_> = (0..6).map(|_| accept(&mut open)).collect();
        assert_eq!(accepted, [0, 1, 2, 0, 1, 2]);
        open[1].clear();
        let accepted: Vec<_> = (0..5).map(|_| accept(&mut open)).collect();
        assert_eq!(accepted, [1, 1, 2, 0, 1]);

        let mut short_lived: Vec<Vec<Place>> = vec![Vec::new(); 3];
        for places in &mut open {
            places.clear();
        }
        let one_at_a_time: Vec<_> = (0..4)
            .map(|_| {
                let index = accept(&mut short_lived);
                short_lived[index].clear();
                index
            })
            .collect();
        assert_eq!(one_at_a_time, [2, 0, 1, 2]);
    }
}
