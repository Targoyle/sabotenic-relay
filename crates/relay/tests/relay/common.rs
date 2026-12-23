use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sabotenic_proto::Event;
use sabotenic_proto::signing::SigningKey;
use sabotenic_relay::config::{Config, ListenAddress};
use sabotenic_relay::{Draft, Relay};
use serde_json::{Value, json};
use tempfile::TempDir;
use tungstenite::client::IntoClientRequest;
use tungstenite::{Error, HandshakeError, Message, WebSocket};

pub const PATIENCE: Duration = Duration::from_secs(20);
const QUIET: Duration = Duration::from_millis(300);
const WATCH: &str = "watch";
const AFTER_CLOSE: &str = "after close";

pub struct TestRelay {
    relay: Option<Relay>,
    config: Config,
    dir: TempDir,
}

impl TestRelay {
    pub fn start(adjust: impl FnOnce(&mut Config)) -> Self {
        let dir = temporary_dir();
        let mut config = small_config(dir.path());
        adjust(&mut config);
        Self {
            relay: Some(Relay::start(config.clone()).unwrap()),
            config,
            dir,
        }
    }

    pub fn publish(&self, draft: Draft) {
        self.relay.as_ref().unwrap().publish(draft).unwrap();
    }

    pub fn listen_address(&self) -> &ListenAddress {
        self.relay.as_ref().unwrap().local_addr()
    }

    pub fn address(&self) -> SocketAddr {
        match self.listen_address() {
            ListenAddress::Tcp(address) => *address,
            other => panic!("TCP ポートで待ち受けているはず: {other}"),
        }
    }

    pub fn metrics_listen_address(&self) -> Option<&ListenAddress> {
        self.relay.as_ref().unwrap().metrics_addr()
    }

    pub fn metrics_address(&self) -> SocketAddr {
        match self.metrics_listen_address() {
            Some(ListenAddress::Tcp(address)) => *address,
            other => panic!("計測値を TCP ポートで返しているはず: {other:?}"),
        }
    }

    pub fn stop(&mut self) {
        self.relay.take().unwrap().stop().unwrap();
    }

    pub fn reason_not_to_start(&self) -> String {
        assert!(self.relay.is_none(), "停止してから呼び出す");
        Relay::start(self.config.clone()).unwrap_err().to_string()
    }

    pub fn restart(&mut self) {
        if self.relay.is_some() {
            self.stop();
        }
        self.relay = Some(Relay::start(self.config.clone()).unwrap());
    }

    pub fn adjust(&mut self, adjust: impl FnOnce(&mut Config)) {
        adjust(&mut self.config);
    }

    pub fn folder(&self) -> &Path {
        self.dir.path()
    }

    pub fn dial(&self) -> TcpStream {
        let stream = TcpStream::connect(self.address()).unwrap();
        stream.set_read_timeout(Some(PATIENCE)).unwrap();
        stream.set_write_timeout(Some(PATIENCE)).unwrap();
        stream
    }

    pub fn try_connect_with(&self, headers: &[(&'static str, &str)]) -> Result<Client, u16> {
        Client::shake_hands(self.dial(), headers)
    }

    pub fn connect(&self) -> Client {
        self.try_connect_with(&[])
            .unwrap_or_else(|status| panic!("接続できない（{status}）"))
    }

    pub fn http(&self, request: &str) -> String {
        exchange(self.dial(), request)
    }

    pub fn information(&self) -> Value {
        let response = self.http(
            "GET / HTTP/1.1\r\nHost: relay.example\r\nAccept: application/nostr+json\r\n\r\n",
        );
        let (_, body) = response.split_once("\r\n\r\n").unwrap();
        serde_json::from_str(body).unwrap()
    }
}

pub fn exchange(mut stream: impl Read + Write, request: &str) -> String {
    stream.write_all(request.as_bytes()).unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    response
}

pub trait Dialed: Read + Write {
    fn wait_at_most(&self, timeout: Duration);
}

impl Dialed for TcpStream {
    fn wait_at_most(&self, timeout: Duration) {
        self.set_read_timeout(Some(timeout)).unwrap();
    }
}

#[cfg(unix)]
impl Dialed for UnixStream {
    fn wait_at_most(&self, timeout: Duration) {
        self.set_read_timeout(Some(timeout)).unwrap();
    }
}

pub struct Client<S = TcpStream> {
    pub socket: WebSocket<S>,
}

impl<S: Dialed> Client<S> {
    pub fn shake_hands(stream: S, headers: &[(&'static str, &str)]) -> Result<Self, u16> {
        let mut request = "ws://relay.example/".into_client_request().unwrap();
        for (name, value) in headers {
            request.headers_mut().append(*name, value.parse().unwrap());
        }
        match tungstenite::client(request, stream) {
            Ok((socket, _)) => Ok(Self { socket }),
            Err(HandshakeError::Failure(Error::Http(response))) => Err(response.status().as_u16()),
            Err(HandshakeError::Failure(_)) => Err(0),
            Err(HandshakeError::Interrupted(_)) => panic!("ハンドシェイクが時間内に終わらない"),
        }
    }

    pub fn send_text(&mut self, text: impl Into<String>) {
        self.socket.send(Message::text(text.into())).unwrap();
    }

    pub fn send(&mut self, message: Value) {
        self.send_text(message.to_string());
    }

    pub fn recv(&mut self) -> Value {
        loop {
            match self.socket.read().unwrap() {
                Message::Text(text) => return serde_json::from_str(&text).unwrap(),
                Message::Ping(_) | Message::Pong(_) => {}
                other => panic!("テキストのはず: {other:?}"),
            }
        }
    }

    pub fn publish(&mut self, event: &Event) -> (bool, String) {
        self.send_text(event_message(event));
        let ok = self.recv();
        assert_eq!(ok[0], "OK", "{ok}");
        assert_eq!(ok[1], hex_id(event), "{ok}");
        (ok[2].as_bool().unwrap(), ok[3].as_str().unwrap().to_owned())
    }

    pub fn publish_accepted(&mut self, event: &Event) {
        assert_eq!(self.publish(event), (true, String::new()));
    }

    pub fn query(&mut self, id: &str, filter: Value) -> Vec<Value> {
        self.send(json!(["REQ", id, filter]));
        let mut events = Vec::new();
        loop {
            let message = self.recv();
            assert_eq!(message[1], id, "{message}");
            match message[0].as_str().unwrap() {
                "EVENT" => events.push(message[2].clone()),
                "EOSE" => return events,
                _ => panic!("EVENT か EOSE のはず: {message}"),
            }
        }
    }

    pub fn watch_for_delivery_of(&mut self, event: &Event) {
        let only_this = json!({"ids": [hex_id(event)], "limit": 0});
        assert!(self.query(WATCH, only_this).is_empty());
    }

    pub fn wait_for_watched_delivery(&mut self) {
        let delivered = self.recv();
        assert_eq!(
            (&delivered[0], &delivered[1]),
            (&json!("EVENT"), &json!(WATCH)),
            "{delivered}"
        );
        self.close_subscription(WATCH);
    }

    pub fn close_subscription(&mut self, id: &str) {
        self.send(json!(["CLOSE", id]));
        self.send(json!(["COUNT", AFTER_CLOSE, {"ids": ["0".repeat(64)]}]));
        loop {
            let message = self.recv();
            if message[1] == AFTER_CLOSE {
                return;
            }
            assert_eq!(
                (&message[0], &message[1]),
                (&json!("EVENT"), &json!(id)),
                "{message}"
            );
        }
    }

    pub fn expect_silence(&mut self) {
        self.socket.get_ref().wait_at_most(QUIET);
        match self.socket.read() {
            Err(error) if is_read_timeout(&error) => {}
            other => panic!("何も届かないはず: {other:?}"),
        }
        self.socket.get_ref().wait_at_most(PATIENCE);
    }

    pub fn wait_for_close(&mut self) -> Option<u16> {
        loop {
            match self.socket.read() {
                Ok(Message::Close(frame)) => return frame.map(|frame| frame.code.into()),
                Ok(_) => {}
                Err(error) if is_read_timeout(&error) => panic!("時間内に閉じない"),
                Err(_) => return None,
            }
        }
    }
}

pub fn is_read_timeout(error: &Error) -> bool {
    matches!(
        error,
        Error::Io(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut)
    )
}

pub fn temporary_dir() -> TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

pub fn small_config(dir: &Path) -> Config {
    let mut config = Config::default();
    config.server.listen = SocketAddr::from(([127, 0, 0, 1], 0)).into();
    config.server.workers = 3;
    config.storage.path = dir.join("db");
    config.storage.map_size_mib = 16;
    config.storage.write_budget = 128;
    config.limits.event_rate_per_sec = 0;
    config.limits.event_burst = 0;
    config.limits.req_rate_per_sec = 0;
    config.limits.req_burst = 0;
    config
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

pub fn note(seed: u64, created_at: u64, content: impl Into<String>) -> Event {
    SigningKey::from_seed(seed).sign_event(created_at, 1, vec![], content)
}

pub fn event_message(event: &Event) -> String {
    let mut json = b"[\"EVENT\",".to_vec();
    event.write_json(&mut json);
    json.push(b']');
    String::from_utf8(json).unwrap()
}

pub fn hex_id(event: &Event) -> String {
    sabotenic_proto::hex::encode(&event.id)
}

pub fn author(event: &Event) -> String {
    sabotenic_proto::hex::encode(&event.pubkey)
}

pub fn wait_until(what: &str, mut is_true: impl FnMut() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !is_true() {
        assert!(
            Instant::now() < deadline,
            "制限時間内に条件を満たさない: {what}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}
