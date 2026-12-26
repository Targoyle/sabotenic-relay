use std::collections::HashMap;
use std::io;
use std::net::{SocketAddr, ToSocketAddrs};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::thread;

use crate::deadline::{Deadline, timed_out};

const MAX_ADDRESSES: usize = 8;

type Lookup = fn(&str, u16) -> io::Result<Vec<SocketAddr>>;
type Answer = Receiver<io::Result<Vec<SocketAddr>>>;

#[derive(Debug)]
pub struct Resolver {
    lookup: Lookup,
    unfinished: HashMap<(String, u16), Answer>,
}

impl Resolver {
    pub fn system() -> Self {
        Self::with(|host, port| {
            Ok((host, port)
                .to_socket_addrs()?
                .take(MAX_ADDRESSES)
                .collect())
        })
    }

    fn with(lookup: Lookup) -> Self {
        Self {
            lookup,
            unfinished: HashMap::new(),
        }
    }

    pub fn resolve(
        &mut self,
        host: &str,
        port: u16,
        deadline: Deadline,
    ) -> io::Result<Vec<SocketAddr>> {
        if let Ok(address) = host.parse() {
            return Ok(vec![SocketAddr::new(address, port)]);
        }
        let name = (host.to_owned(), port);
        let still_running = self
            .unfinished
            .remove(&name)
            .filter(|answer| matches!(answer.try_recv(), Err(TryRecvError::Empty)));
        let answer = match still_running {
            Some(answer) => answer,
            None => self.start(host.to_owned(), port)?,
        };
        let remaining = deadline.remaining().unwrap_or_default();
        match answer.recv_timeout(remaining) {
            Ok(addresses) => addresses,
            Err(RecvTimeoutError::Timeout) => {
                self.unfinished.insert(name, answer);
                Err(timed_out())
            }
            Err(RecvTimeoutError::Disconnected) => {
                Err(io::Error::other("the name lookup ended without an answer"))
            }
        }
    }

    fn start(&self, host: String, port: u16) -> io::Result<Answer> {
        let (sender, answer) = mpsc::sync_channel(1);
        let lookup = self.lookup;
        thread::Builder::new()
            .name("name-lookup".to_owned())
            .spawn(move || {
                let _ = sender.send(lookup(&host, port));
            })?;
        Ok(answer)
    }
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Condvar, Mutex};
    use std::time::Duration;

    use super::*;

    const SHORT: Duration = Duration::from_millis(20);
    const LONG: Duration = Duration::from_secs(20);

    #[test]
    fn ip_アドレスは問い合わせずにそのまま使う() {
        let mut resolver = Resolver::with(|_, _| panic!("問い合わせないはず"));
        for (host, shown) in [("127.0.0.1", "127.0.0.1:1"), ("::1", "[::1]:1")] {
            let deadline = Deadline::after(LONG);
            let addresses = resolver.resolve(host, 1, deadline).unwrap();
            assert_eq!(addresses, [shown.parse().unwrap()]);
        }
    }

    #[test]
    fn 応答の遅い名前解決は期限で打ち切り_終わるまで同じ問い合わせを増やさない() {
        static STARTED: AtomicUsize = AtomicUsize::new(0);
        static RELEASED: Mutex<bool> = Mutex::new(false);
        static CHANGED: Condvar = Condvar::new();
        let mut resolver = Resolver::with(|_, port| {
            STARTED.fetch_add(1, Ordering::SeqCst);
            let released = RELEASED.lock().unwrap();
            drop(CHANGED.wait_while(released, |released| !*released).unwrap());
            Ok(vec![SocketAddr::from(([127, 0, 0, 1], port))])
        });
        for _ in 0..3 {
            let deadline = Deadline::after(SHORT);
            let error = resolver.resolve("relay.example", 7, deadline).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::TimedOut);
        }
        *RELEASED.lock().unwrap() = true;
        CHANGED.notify_all();
        let addresses = resolver.resolve("relay.example", 7, Deadline::after(LONG));
        assert_eq!(addresses.unwrap()[0].port(), 7);
        assert!((1..=2).contains(&STARTED.load(Ordering::SeqCst)));
    }

    #[test]
    fn 名前解決の失敗は次の問い合わせに持ち越さない() {
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        let mut resolver = Resolver::with(|_, port| match CALLS.fetch_add(1, Ordering::SeqCst) {
            0 => Err(ErrorKind::NotFound.into()),
            _ => Ok(vec![SocketAddr::from(([127, 0, 0, 1], port))]),
        });
        let mut resolve = || resolver.resolve("relay.example", 7, Deadline::after(LONG));
        assert_eq!(resolve().unwrap_err().kind(), ErrorKind::NotFound);
        assert!(resolve().is_ok());
    }
}
