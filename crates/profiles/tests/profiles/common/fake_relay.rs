use std::fmt::Debug;
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use sabotenic_profiles::deadline::Timeouts;
use sabotenic_proto::{ClientMessage, Event, MessageLimits, hex};
use tungstenite::handshake::server::Request;
use tungstenite::http::HeaderMap;
use tungstenite::{Error, Message, WebSocket};

use super::PATIENCE;

const QUIET: Duration = Duration::from_millis(30);

pub struct Published {
    pub event: Event,
    pub headers: HeaderMap,
}

pub struct FakeRelay {
    is_stopping: Arc<AtomicBool>,
    accepting: Option<JoinHandle<()>>,
    wake_and_clean_up: Box<dyn Fn()>,
    pub published: Receiver<Published>,
}

impl FakeRelay {
    pub fn storing_everything(path: &Path) -> Self {
        Self::start(path, |event| vec![ok(event, true, "")])
    }

    pub fn start(path: &Path, answer: impl Fn(&Event) -> Vec<String> + Send + 'static) -> Self {
        let listener = UnixListener::bind(path).unwrap();
        let path = path.to_owned();
        let accept = move || listener.accept().unwrap().0;
        Self::accepting(accept, answer, move || {
            let _ = UnixStream::connect(&path);
            let _ = std::fs::remove_file(&path);
        })
    }

    pub fn on_loopback(
        answer: impl Fn(&Event) -> Vec<String> + Send + 'static,
    ) -> (Self, SocketAddr) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let accept = move || listener.accept().unwrap().0;
        let relay = Self::accepting(accept, answer, move || {
            let _ = TcpStream::connect(address);
        });
        (relay, address)
    }

    fn accepting<S: Read + Write + Timeouts + Debug>(
        accept: impl Fn() -> S + Send + 'static,
        answer: impl Fn(&Event) -> Vec<String> + Send + 'static,
        wake_and_clean_up: impl Fn() + 'static,
    ) -> Self {
        let is_stopping = Arc::new(AtomicBool::new(false));
        let (sender, published) = mpsc::channel();
        let stopping = is_stopping.clone();
        let accepting = thread::spawn(move || {
            loop {
                let stream = accept();
                if stopping.load(Ordering::SeqCst) {
                    break;
                }
                serve(stream, &answer, &sender);
            }
        });
        Self {
            is_stopping,
            accepting: Some(accepting),
            wake_and_clean_up: Box::new(wake_and_clean_up),
            published,
        }
    }
}

impl Drop for FakeRelay {
    fn drop(&mut self) {
        self.is_stopping.store(true, Ordering::SeqCst);
        (self.wake_and_clean_up)();
        let ended = self.accepting.take().map(JoinHandle::join);
        assert!(thread::panicking() || matches!(ended, Some(Ok(()))));
    }
}

fn serve<S: Read + Write + Timeouts + Debug>(
    stream: S,
    answer: &impl Fn(&Event) -> Vec<String>,
    published: &Sender<Published>,
) {
    stream.limit_read(PATIENCE).unwrap();
    let mut headers = HeaderMap::new();
    let accepted = tungstenite::accept_hdr(stream, |request: &Request, response| {
        headers = request.headers().clone();
        Ok(response)
    });
    let Ok(mut socket) = accepted else {
        return;
    };
    let _ = socket.send(Message::text(r#"["AUTH","challenge"]"#));
    while let Ok(message) = socket.read() {
        let Message::Text(text) = message else {
            continue;
        };
        let parsed = ClientMessage::parse(text.as_bytes(), &MessageLimits::default());
        let Ok(ClientMessage::Event(event)) = parsed else {
            panic!("EVENT だけが届くはず: {text}");
        };
        assert_waits_for_answer(&mut socket);
        let answers = answer(&event);
        let headers = headers.clone();
        let _ = published.send(Published { event, headers });
        for answer in answers {
            let _ = socket.send(Message::text(answer));
        }
    }
}

fn assert_waits_for_answer<S: Read + Write + Timeouts + Debug>(socket: &mut WebSocket<S>) {
    socket.get_ref().limit_read(QUIET).unwrap();
    match socket.read() {
        Err(Error::Io(error)) if error.kind() == ErrorKind::WouldBlock => {}
        other => panic!("OK を返す前に次のメッセージが届いた: {other:?}"),
    }
    socket.get_ref().limit_read(PATIENCE).unwrap();
}

pub fn ok(event: &Event, accepted: bool, reason: &str) -> String {
    let id = hex::encode(&event.id);
    format!(r#"["OK","{id}",{accepted},"{reason}"]"#)
}
