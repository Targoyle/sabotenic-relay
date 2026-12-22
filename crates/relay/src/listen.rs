use std::io::{self, Write};
use std::net::{IpAddr, SocketAddr, TcpListener as StdListener};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::spawn_local;
use tokio::time::sleep;

use crate::admission::{Admission, ConnectionPermit};
use crate::client_address::ClientAddressPolicy;
use crate::connection::serve;
use crate::handshake::{REFUSAL_FOR_SOURCE, REFUSAL_WHEN_FULL};
use crate::worker::Worker;

const BACKLOG: i32 = 1024;
const PAUSE_AFTER_ACCEPT_ERROR: Duration = Duration::from_millis(100);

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

async fn accept_one(
    listener: &TcpListener,
    admission: &Arc<Admission>,
    addresses: &ClientAddressPolicy,
) -> Option<Accepted> {
    let (stream, peer) = match listener.accept().await {
        Ok((stream, peer)) => (stream, peer.ip()),
        Err(error) => {
            if !is_about_one_connection(&error) {
                tracing::error!(%error, "接続を受け付けられない");
                sleep(PAUSE_AFTER_ACCEPT_ERROR).await;
            }
            return None;
        }
    };
    let Some(mut permit) = admission.enter() else {
        tracing::debug!(%peer, "全体の上限を超えた接続を断った");
        refuse(stream, REFUSAL_WHEN_FULL);
        return None;
    };
    if addresses.trusted_header(peer).is_none() && !permit.count_against(peer) {
        tracing::debug!(%peer, "接続元ごとの上限を超えた接続を断った");
        refuse(stream, REFUSAL_FOR_SOURCE);
        return None;
    }
    Some(Accepted {
        stream,
        peer,
        permit,
    })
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

fn refuse(stream: TcpStream, response: &[u8]) {
    if let Ok(mut stream) = stream.into_std() {
        let _ = stream.write(response);
    }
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
            let listener = match TcpListener::from_std(self.0) {
                Ok(listener) => listener,
                Err(error) => return tracing::error!(%error, "待ち受けを始められない"),
            };
            let shared = worker.shared();
            loop {
                let accepted =
                    accept_one(&listener, &shared.admission, &shared.rules.addresses).await;
                if let Some(Accepted {
                    stream,
                    peer,
                    permit,
                }) = accepted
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
            let listener = match TcpListener::from_std(self.listener) {
                Ok(listener) => listener,
                Err(error) => return tracing::error!(%error, "待ち受けを始められない"),
            };
            let hand_out_in_turn = async {
                for worker in self.workers.iter().cycle() {
                    let accepted = loop {
                        if let Some(accepted) = accept_one(&listener, &admission, &addresses).await
                        {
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
