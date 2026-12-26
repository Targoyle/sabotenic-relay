use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::thread;

use rustls::{ServerConfig, ServerConnection, StreamOwned};
use sabotenic_profiles::config::SourceUrl;
use sabotenic_proto::{ClientMessage, Event, MessageLimits, Pubkey};
use tungstenite::{Message, WebSocket};

use super::certificates::{
    server_with_another_name, server_with_unknown_authority, trusted_server,
};
use super::{PATIENCE, json_of};

pub type SourceSocket = WebSocket<StreamOwned<ServerConnection, TcpStream>>;

pub struct FakeSource {
    port: u16,
    pub requests: Receiver<Vec<Pubkey>>,
}

impl FakeSource {
    pub fn start(behave: impl Fn(&mut SourceSocket, &[Pubkey]) + Send + Sync + 'static) -> Self {
        Self::serve(trusted_server(), behave)
    }

    pub fn answering(events: Vec<Event>) -> Self {
        Self::start(move |socket, authors| {
            for event in &events {
                if authors.contains(&event.pubkey) {
                    send(socket, &event_message(&json_of(event)));
                }
            }
            send(socket, r#"["EOSE","profiles"]"#);
        })
    }

    pub fn with_unknown_authority() -> Self {
        Self::serve(server_with_unknown_authority(), |_, _| {})
    }

    pub fn with_another_name() -> Self {
        Self::serve(server_with_another_name(), |_, _| {})
    }

    pub fn raw(behave: impl Fn(TcpStream) + Send + Sync + 'static) -> Self {
        let (_, requests) = mpsc::channel();
        Self {
            port: accept_with(behave),
            requests,
        }
    }

    pub fn encrypted(
        behave: impl Fn(StreamOwned<ServerConnection, TcpStream>) + Send + Sync + 'static,
    ) -> Self {
        Self::raw(move |stream| behave(encrypt(stream, trusted_server())))
    }

    fn serve(
        tls: Arc<ServerConfig>,
        behave: impl Fn(&mut SourceSocket, &[Pubkey]) + Send + Sync + 'static,
    ) -> Self {
        let (sender, requests) = mpsc::channel();
        let port = accept_with(move |stream| {
            let Ok(mut socket) = tungstenite::accept(encrypt(stream, tls.clone())) else {
                return;
            };
            let Ok(Message::Text(text)) = socket.read() else {
                return;
            };
            let limits = MessageLimits::default();
            let message = ClientMessage::parse(text.as_bytes(), &limits).unwrap();
            let ClientMessage::Req(request) = message else {
                panic!("最初のメッセージは REQ のはず: {text}");
            };
            let authors = request.filters[0].authors.clone().unwrap();
            let _ = sender.send(authors.clone());
            behave(&mut socket, &authors);
            while socket.read().is_ok() {}
        });
        Self { port, requests }
    }

    pub fn url_text(&self) -> String {
        format!("wss://localhost:{}/", self.port)
    }

    pub fn url(&self) -> SourceUrl {
        SourceUrl::try_from(self.url_text()).unwrap()
    }

    pub fn url_by_address(&self) -> SourceUrl {
        SourceUrl::try_from(format!("wss://127.0.0.1:{}/", self.port)).unwrap()
    }
}

fn encrypt(stream: TcpStream, tls: Arc<ServerConfig>) -> StreamOwned<ServerConnection, TcpStream> {
    StreamOwned::new(ServerConnection::new(tls).unwrap(), stream)
}

fn accept_with(behave: impl Fn(TcpStream) + Send + Sync + 'static) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let behave = Arc::new(behave);
    thread::spawn(move || {
        for stream in listener.incoming().map_while(Result::ok) {
            stream.set_read_timeout(Some(PATIENCE)).unwrap();
            stream.set_write_timeout(Some(PATIENCE)).unwrap();
            stream.set_nodelay(true).unwrap();
            let behave = behave.clone();
            thread::spawn(move || behave(stream));
        }
    });
    port
}

pub fn send(socket: &mut SourceSocket, text: &str) {
    let _ = socket.send(Message::text(text));
}

pub fn event_message(event: &str) -> String {
    format!(r#"["EVENT","profiles",{event}]"#)
}
