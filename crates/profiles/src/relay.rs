use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use sabotenic_proto::Pubkey;
use tungstenite::client::IntoClientRequest;
use tungstenite::{Message, WebSocket};

use crate::config::{Relay as RelayConfig, RelayAddress};
use crate::deadline::{Deadline, DeadlineStream, Timeouts};
use crate::excerpt::excerpt;
use crate::messages::{self, Incoming};
use crate::selection::Profile;
use crate::source::{shake_hands, websocket_limits};

const MAX_ANSWER_BYTES: usize = 64 * 1024;
const MAX_MESSAGES_PER_EVENT: usize = 32;
#[cfg(unix)]
const LOCAL_URL: &str = "ws://localhost/";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    Stored,
    Duplicate,
    Outdated,
    Refused,
    Undelivered,
}

#[derive(Debug, thiserror::Error)]
enum RelayError {
    #[error("cannot connect to the relay: {0}")]
    Connect(#[from] io::Error),
    #[error("cannot exchange messages with the relay: {0}")]
    WebSocket(Box<tungstenite::Error>),
    #[error("the relay ended the connection")]
    Disconnected,
    #[error("the relay did not answer the event")]
    NoAnswer,
    #[error("the relay cannot store events now: {0}")]
    NotNow(String),
}

impl From<tungstenite::Error> for RelayError {
    fn from(error: tungstenite::Error) -> Self {
        Self::WebSocket(Box::new(error))
    }
}

#[derive(Debug)]
pub struct RelayClient {
    config: RelayConfig,
    timeout: Duration,
}

impl RelayClient {
    pub fn new(config: RelayConfig, timeout: Duration) -> Self {
        Self { config, timeout }
    }

    pub fn deliver(&self, profiles: &[Profile]) -> Vec<(Pubkey, Delivery)> {
        let mut deliveries = Vec::with_capacity(profiles.len());
        if !profiles.is_empty()
            && let Err(error) = self.connect_and_publish(profiles, &mut deliveries)
        {
            tracing::debug!(error = %excerpt(error), "cannot deliver all profiles");
        }
        let undelivered = profiles.iter().skip(deliveries.len());
        let undelivered: Vec<_> = undelivered
            .map(|profile| (profile.pubkey, Delivery::Undelivered))
            .collect();
        deliveries.extend(undelivered);
        deliveries
    }

    fn connect_and_publish(
        &self,
        profiles: &[Profile],
        deliveries: &mut Vec<(Pubkey, Delivery)>,
    ) -> Result<(), RelayError> {
        match &self.config.address {
            #[cfg(unix)]
            RelayAddress::Unix(path) => {
                let stream = connect_to_unix_socket(path.as_path(), self.timeout)?;
                self.publish_all(stream, LOCAL_URL, profiles, deliveries)
            }
            #[cfg(not(unix))]
            RelayAddress::Unix(_) => Err(io::Error::from(io::ErrorKind::Unsupported).into()),
            RelayAddress::Loopback(address) => {
                let stream = TcpStream::connect_timeout(address, self.timeout)?;
                stream.set_nodelay(true)?;
                self.publish_all(stream, &format!("ws://{address}/"), profiles, deliveries)
            }
        }
    }

    fn publish_all<S: Read + Write + Timeouts>(
        &self,
        stream: S,
        url: &str,
        profiles: &[Profile],
        deliveries: &mut Vec<(Pubkey, Delivery)>,
    ) -> Result<(), RelayError> {
        let stream = DeadlineStream::new(stream, Deadline::after(self.timeout));
        let mut request = url.into_client_request()?;
        self.config.headers.add_to(request.headers_mut());
        let limits = websocket_limits(MAX_ANSWER_BYTES);
        let (mut socket, _response) = shake_hands(request, stream, limits)?;
        for profile in profiles {
            let deadline = Deadline::after(self.timeout);
            socket.get_mut().set_deadline(deadline);
            deliveries.push((profile.pubkey, publish(&mut socket, profile)?));
        }
        if let Err(error) = socket.close(None).and_then(|()| socket.flush()) {
            tracing::debug!(
                error = %excerpt(error),
                "cannot end the connection to the relay properly"
            );
        }
        Ok(())
    }
}

#[cfg(unix)]
fn connect_to_unix_socket(
    path: &std::path::Path,
    timeout: Duration,
) -> io::Result<std::os::unix::net::UnixStream> {
    use socket2::{Domain, SockAddr, Socket, Type};

    let socket = Socket::new(Domain::UNIX, Type::STREAM, None)?;
    socket.set_write_timeout(Some(timeout))?;
    socket.connect(&SockAddr::unix(path)?)?;
    Ok(socket.into())
}

fn publish<S: Read + Write>(
    socket: &mut WebSocket<S>,
    profile: &Profile,
) -> Result<Delivery, RelayError> {
    socket.send(Message::text(messages::publication_of(&profile.json)))?;
    for _ in 0..MAX_MESSAGES_PER_EVENT {
        let text = match socket.read()? {
            Message::Text(text) => text,
            Message::Close(_) => return Err(RelayError::Disconnected),
            _ => continue,
        };
        match messages::parse(&text) {
            Ok(Incoming::Ok {
                event_id,
                accepted,
                reason,
            }) if event_id == profile.id => return judge(accepted, &reason),
            Ok(Incoming::Notice { text }) => {
                tracing::debug!(text = %excerpt(text), "received a notice from the relay");
            }
            Ok(_) => {}
            Err(reason) => tracing::debug!(%reason, "ignored a message from the relay"),
        }
    }
    Err(RelayError::NoAnswer)
}

fn judge(accepted: bool, reason: &str) -> Result<Delivery, RelayError> {
    let prefix = reason.split_once(':').map_or("", |(prefix, _)| prefix);
    match (accepted, prefix) {
        (true, "duplicate") => Ok(Delivery::Duplicate),
        (true, _) => Ok(Delivery::Stored),
        (false, "duplicate") => Ok(Delivery::Outdated),
        (false, "rate-limited" | "error") => Err(RelayError::NotNow(reason.to_owned())),
        (false, _) => {
            tracing::debug!(reason = %excerpt(reason), "the relay refused a profile");
            Ok(Delivery::Refused)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn リレーの応答から結果を決める() {
        for (accepted, reason, expected) in [
            (true, "", Some(Delivery::Stored)),
            (true, "welcome", Some(Delivery::Stored)),
            (
                true,
                "duplicate: already have this event",
                Some(Delivery::Duplicate),
            ),
            (
                false,
                "duplicate: a newer version of this event is already stored",
                Some(Delivery::Outdated),
            ),
            (false, "blocked: x", Some(Delivery::Refused)),
            (false, "", Some(Delivery::Refused)),
            (false, "rate-limited: too many requests", None),
            (false, "error: could not store the event", None),
        ] {
            assert_eq!(judge(accepted, reason).ok(), expected, "{reason}");
        }
    }
}
