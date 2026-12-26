use std::io::{self, ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use rustls::{ClientConfig, ClientConnection, StreamOwned};
use sabotenic_proto::Pubkey;
use tungstenite::client::IntoClientRequest;
use tungstenite::handshake::HandshakeError;
use tungstenite::http::header::{HeaderValue, USER_AGENT};
use tungstenite::protocol::WebSocketConfig;
use tungstenite::{Message, WebSocket};

use crate::config::SourceUrl;
use crate::deadline::{Deadline, DeadlineStream, timed_out};
use crate::excerpt::excerpt;
use crate::messages::{self, Incoming, SUBSCRIPTION};
use crate::resolver::Resolver;
use crate::selection::{Profile, Selection};

const MESSAGES_PER_AUTHOR: usize = 4;
const EXTRA_MESSAGES: usize = 64;
const READ_BUFFER_BYTES: usize = 16 * 1024;
const PRODUCT: &str = concat!("sabotenic-profiles/", env!("CARGO_PKG_VERSION"));

type SourceStream = StreamOwned<ClientConnection, DeadlineStream<TcpStream>>;

#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    #[error("cannot resolve the host name: {0}")]
    Resolve(io::Error),
    #[error("cannot connect: {0}")]
    Connect(io::Error),
    #[error("cannot start TLS: {0}")]
    Tls(#[from] rustls::Error),
    #[error("cannot exchange messages: {0}")]
    WebSocket(Box<tungstenite::Error>),
    #[error("the source ended the connection before the end of the stored events")]
    Disconnected,
    #[error("the source closed the subscription: {0}")]
    Closed(String),
    #[error("the source sent more than {0} messages")]
    TooManyMessages(usize),
}

impl From<tungstenite::Error> for SourceError {
    fn from(error: tungstenite::Error) -> Self {
        Self::WebSocket(Box::new(error))
    }
}

#[derive(Debug)]
pub struct Answer {
    pub profiles: Vec<Profile>,
    pub result: Result<(), SourceError>,
}

#[derive(Debug)]
pub struct SourceClient {
    tls: Arc<ClientConfig>,
    resolver: Resolver,
    timeout: Duration,
    max_message_bytes: usize,
}

impl SourceClient {
    pub fn new(tls: Arc<ClientConfig>, timeout: Duration, max_message_bytes: usize) -> Self {
        Self {
            tls,
            resolver: Resolver::system(),
            timeout,
            max_message_bytes,
        }
    }

    pub fn ask(&mut self, source: &SourceUrl, authors: &[Pubkey]) -> Answer {
        let mut selection = Selection::new(authors, self.max_message_bytes);
        let deadline = Deadline::after(self.timeout);
        let result = self
            .open(source, deadline)
            .and_then(|mut socket| receive_profiles(&mut socket, authors, &mut selection));
        Answer {
            profiles: selection.into_profiles(),
            result,
        }
    }

    fn open(
        &mut self,
        source: &SourceUrl,
        deadline: Deadline,
    ) -> Result<WebSocket<SourceStream>, SourceError> {
        let addresses = self
            .resolver
            .resolve(source.host(), source.port(), deadline)
            .map_err(SourceError::Resolve)?;
        let stream = connect(&addresses, deadline).map_err(SourceError::Connect)?;
        let connection = ClientConnection::new(self.tls.clone(), source.server_name().clone())?;
        let stream = StreamOwned::new(connection, DeadlineStream::new(stream, deadline));
        let mut request = source.uri().into_client_request()?;
        let headers = request.headers_mut();
        headers.insert(USER_AGENT, HeaderValue::from_static(PRODUCT));
        let limits = websocket_limits(self.max_message_bytes);
        let (socket, _response) = shake_hands(request, stream, limits)?;
        Ok(socket)
    }
}

pub(crate) fn websocket_limits(max_message_bytes: usize) -> WebSocketConfig {
    WebSocketConfig::default()
        .read_buffer_size(READ_BUFFER_BYTES)
        .write_buffer_size(0)
        .max_message_size(Some(max_message_bytes))
        .max_frame_size(Some(max_message_bytes))
}

pub(crate) fn shake_hands<S: Read + Write>(
    request: tungstenite::handshake::client::Request,
    stream: S,
    limits: WebSocketConfig,
) -> Result<(WebSocket<S>, tungstenite::handshake::client::Response), tungstenite::Error> {
    tungstenite::client::client_with_config(request, stream, Some(limits)).map_err(|error| {
        match error {
            HandshakeError::Failure(error) => error,
            HandshakeError::Interrupted(_) => timed_out().into(),
        }
    })
}

fn connect(addresses: &[SocketAddr], deadline: Deadline) -> io::Result<TcpStream> {
    let mut failure = io::Error::new(ErrorKind::NotFound, "the host name has no address");
    let mut untried = u32::try_from(addresses.len()).unwrap_or(u32::MAX);
    for address in addresses {
        let share = deadline.remaining()?.checked_div(untried);
        untried = untried.saturating_sub(1);
        match TcpStream::connect_timeout(address, share.unwrap_or_default()) {
            Ok(stream) => {
                stream.set_nodelay(true)?;
                return Ok(stream);
            }
            Err(error) => failure = error,
        }
    }
    Err(failure)
}

fn receive_profiles<S: Read + Write>(
    socket: &mut WebSocket<S>,
    authors: &[Pubkey],
    selection: &mut Selection,
) -> Result<(), SourceError> {
    socket.send(Message::text(messages::request_for(authors)))?;
    let max_messages = authors
        .len()
        .saturating_mul(MESSAGES_PER_AUTHOR)
        .saturating_add(EXTRA_MESSAGES);
    for _ in 0..max_messages {
        let text = match socket.read()? {
            Message::Text(text) => text,
            Message::Close(_) => return Err(SourceError::Disconnected),
            _ => continue,
        };
        match messages::parse(&text) {
            Ok(Incoming::Event {
                subscription,
                event,
            }) if subscription == SUBSCRIPTION => {
                if let Err(reason) = selection.offer(event) {
                    tracing::debug!(%reason, "ignored an event from the source");
                }
            }
            Ok(Incoming::EndOfStored { subscription }) if subscription == SUBSCRIPTION => {
                say_goodbye(socket);
                return Ok(());
            }
            Ok(Incoming::Closed {
                subscription,
                reason,
            }) if subscription == SUBSCRIPTION => {
                return Err(SourceError::Closed(reason));
            }
            Ok(Incoming::Notice { text }) => {
                tracing::debug!(text = %excerpt(text), "received a notice from the source");
            }
            Ok(_) => {}
            Err(reason) => tracing::debug!(%reason, "ignored a message from the source"),
        }
    }
    Err(SourceError::TooManyMessages(max_messages))
}

fn say_goodbye<S: Read + Write>(socket: &mut WebSocket<S>) {
    let said = socket
        .send(Message::text(messages::end_of_request()))
        .and_then(|()| socket.close(None))
        .and_then(|()| socket.flush());
    if let Err(error) = said {
        tracing::debug!(
            error = %excerpt(error),
            "cannot end the connection to the source properly"
        );
    }
}
