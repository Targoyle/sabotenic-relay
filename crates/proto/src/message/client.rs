use std::cell::Cell;
use std::fmt;

use serde::de::{self, DeserializeSeed, Deserializer, IgnoredAny, SeqAccess, Visitor};

use super::plain::read_plain_request;
use super::{InvalidSubscriptionId, RelayMessage, SubscriptionId};
use crate::de::{Slot, UintSeed};
use crate::event::{Event, EventError, EventLimits, Id, salvage_id};
use crate::filter::{Filter, FilterError, FilterLimits, FilterSeed, FilterState};
use crate::hex;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageLimits {
    pub max_bytes: usize,
    pub max_filters: usize,
    pub max_total_values: usize,
    pub max_sync_message_bytes: usize,
    pub event: EventLimits,
    pub filter: FilterLimits,
}

impl Default for MessageLimits {
    fn default() -> Self {
        Self {
            max_bytes: 256 * 1024,
            max_filters: 32,
            max_total_values: 5_000,
            max_sync_message_bytes: 64 * 1024,
            event: EventLimits::default(),
            filter: FilterLimits::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientMessage {
    Event(Event),
    Req(Request),
    Close(SubscriptionId),
    Count(Request),
    Auth(Event),
    NegOpen(SyncRequest),
    NegMsg(SyncMessage),
    NegClose(SubscriptionId),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub id: SubscriptionId,
    pub filters: Vec<Filter>,
}

impl Request {
    pub fn value_count(&self) -> usize {
        self.filters.iter().map(Filter::value_count).sum()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncRequest {
    pub id: SubscriptionId,
    pub filter: Filter,
    pub message: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncMessage {
    pub id: SubscriptionId,
    pub message: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RequestKind {
    Req,
    Count,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum MessageErrorKind {
    #[error("message is larger than {max} bytes")]
    TooLarge { max: usize },
    #[error("message is not valid UTF-8")]
    InvalidUtf8,
    #[error("message is not valid JSON")]
    InvalidJson,
    #[error("message is not a JSON array starting with a string")]
    InvalidShape,
    #[error("unknown message type")]
    UnknownType,
    #[error("message has too few elements")]
    MissingElement,
    #[error("message has too many elements")]
    ExtraElement,
    #[error("subscription id must be a string of 1 to 64 characters")]
    InvalidSubscriptionId,
    #[error("message has more than {max} filters")]
    TooManyFilters { max: usize },
    #[error("Negentropy message must be a hex string")]
    InvalidSyncMessage,
    #[error("Negentropy message is longer than {max} bytes")]
    SyncMessageTooLong { max: usize },
    #[error(transparent)]
    Event(#[from] EventError),
    #[error(transparent)]
    Filter(#[from] FilterError),
}

impl MessageErrorKind {
    pub fn is_unsupported(self) -> bool {
        matches!(self, Self::Filter(error) if error.is_unsupported())
    }

    fn reason_prefix(self) -> &'static str {
        match self.is_unsupported() {
            true => "unsupported",
            false => "invalid",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErrorReply {
    Notice,
    Ok(Id),
    Closed {
        request: RequestKind,
        subscription_id: Box<str>,
    },
    NegErr {
        subscription_id: Box<str>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{kind}")]
pub struct ClientMessageError {
    pub kind: MessageErrorKind,
    pub reply: ErrorReply,
}

impl ErrorReply {
    pub fn write_to(&self, message: &str, params: Option<&str>, out: &mut Vec<u8>) {
        match self {
            Self::Notice => RelayMessage::Notice { message },
            Self::Ok(event_id) => RelayMessage::Ok {
                event_id,
                accepted: false,
                message,
                params,
            },
            Self::Closed {
                subscription_id, ..
            } => RelayMessage::Closed {
                subscription_id,
                message,
                params,
            },
            Self::NegErr { subscription_id } => RelayMessage::NegErr {
                subscription_id,
                message,
                max_records: None,
            },
        }
        .write_to(out);
    }
}

impl ClientMessageError {
    pub fn reason(&self) -> String {
        format!("{}: {}", self.kind.reason_prefix(), self.kind)
    }

    pub fn write_reply(&self, out: &mut Vec<u8>) {
        self.reply.write_to(&self.reason(), None, out);
    }
}

impl From<MessageErrorKind> for ClientMessageError {
    fn from(kind: MessageErrorKind) -> Self {
        Self {
            kind,
            reply: ErrorReply::Notice,
        }
    }
}

impl ClientMessage {
    pub fn label_of(message: &str) -> Option<&str> {
        split_label(message).ok().map(|(label, _)| label)
    }

    pub fn parse(message: &[u8], limits: &MessageLimits) -> Result<Self, ClientMessageError> {
        check_size(message.len(), limits)?;
        let message = std::str::from_utf8(message).map_err(|_| MessageErrorKind::InvalidUtf8)?;
        Self::parse_str(message, limits)
    }

    pub fn parse_str(message: &str, limits: &MessageLimits) -> Result<Self, ClientMessageError> {
        check_size(message.len(), limits)?;
        let (label, rest) = split_label(message)?;
        let by_id = |after_id| parse_after_label(message, after_id, limits);
        let request = |kind| match read_plain_request(rest, limits) {
            Some(request) => Ok(request),
            None => parse_request_with_serde(message, kind, limits),
        };
        match label {
            "EVENT" => parse_event(rest, limits).map(Self::Event),
            "AUTH" => parse_event(rest, limits).map(Self::Auth),
            "REQ" => request(RequestKind::Req).map(Self::Req),
            "COUNT" => request(RequestKind::Count).map(Self::Count),
            "CLOSE" => by_id(AfterId::Nothing).map(|(id, _)| Self::Close(id)),
            "NEG-OPEN" => by_id(AfterId::FilterAndSyncMessage).map(|(id, rest)| {
                Self::NegOpen(SyncRequest {
                    id,
                    filter: rest.filters.into_iter().next().unwrap_or_default(),
                    message: rest.sync_message,
                })
            }),
            "NEG-MSG" => by_id(AfterId::SyncMessage).map(|(id, rest)| {
                Self::NegMsg(SyncMessage {
                    id,
                    message: rest.sync_message,
                })
            }),
            "NEG-CLOSE" => by_id(AfterId::Nothing).map(|(id, _)| Self::NegClose(id)),
            _ => Err(MessageErrorKind::UnknownType.into()),
        }
    }
}

fn check_size(len: usize, limits: &MessageLimits) -> Result<(), MessageErrorKind> {
    if len > limits.max_bytes {
        return Err(MessageErrorKind::TooLarge {
            max: limits.max_bytes,
        });
    }
    Ok(())
}

const WHITESPACE: [char; 4] = [' ', '\t', '\n', '\r'];

fn split_label(message: &str) -> Result<(&str, &str), MessageErrorKind> {
    message
        .trim_start_matches(WHITESPACE)
        .strip_prefix('[')
        .and_then(|rest| rest.trim_start_matches(WHITESPACE).strip_prefix('"'))
        .and_then(|rest| rest.split_once('"'))
        .ok_or(MessageErrorKind::InvalidShape)
}

fn parse_event(rest: &str, limits: &MessageLimits) -> Result<Event, ClientMessageError> {
    let rest = rest.trim_start_matches(WHITESPACE);
    let Some(rest) = rest.strip_prefix(',') else {
        return Err(if rest.starts_with(']') {
            MessageErrorKind::MissingElement.into()
        } else {
            MessageErrorKind::InvalidJson.into()
        });
    };
    rest.trim_end_matches(WHITESPACE)
        .strip_suffix(']')
        .ok_or(MessageErrorKind::InvalidJson)
        .and_then(|json| {
            Event::from_json_str(json.trim_matches(WHITESPACE), &limits.event)
                .map_err(MessageErrorKind::Event)
        })
        .map_err(|kind| ClientMessageError {
            kind,
            reply: salvage_id(rest).map_or(ErrorReply::Notice, ErrorReply::Ok),
        })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AfterId {
    Filters(RequestKind),
    FilterAndSyncMessage,
    SyncMessage,
    Nothing,
}

impl AfterId {
    fn error_reply(self, id: Box<str>) -> ErrorReply {
        match self {
            Self::Filters(request) => ErrorReply::Closed {
                request,
                subscription_id: id,
            },
            Self::FilterAndSyncMessage | Self::SyncMessage => ErrorReply::NegErr {
                subscription_id: id,
            },
            Self::Nothing => ErrorReply::Notice,
        }
    }
}

#[derive(Default)]
struct Rest {
    filters: Vec<Filter>,
    sync_message: Vec<u8>,
}

pub(super) fn parse_request_with_serde(
    message: &str,
    kind: RequestKind,
    limits: &MessageLimits,
) -> Result<Request, ClientMessageError> {
    let (id, Rest { filters, .. }) = parse_after_label(message, AfterId::Filters(kind), limits)?;
    Ok(Request { id, filters })
}

fn parse_after_label(
    message: &str,
    after_id: AfterId,
    limits: &MessageLimits,
) -> Result<(SubscriptionId, Rest), ClientMessageError> {
    UintSeed::read_with_fallback(
        |uint| parse_after_label_with(uint, message, after_id, limits),
        |error| match error.kind {
            MessageErrorKind::InvalidJson => true,
            MessageErrorKind::Filter(error) => error.may_come_from_integer(),
            _ => false,
        },
    )
}

fn parse_after_label_with(
    uint: UintSeed,
    message: &str,
    after_id: AfterId,
    limits: &MessageLimits,
) -> Result<(SubscriptionId, Rest), ClientMessageError> {
    let state = State::default();
    let mut deserializer = serde_json::Deserializer::from_str(message);
    let result = deserializer
        .deserialize_seq(RequestVisitor {
            after_id,
            limits,
            uint,
            state: &state,
        })
        .and_then(|parsed| deserializer.end().map(|()| parsed));
    match (result, state.id.take()) {
        (Ok(rest), Some(ReadId::Valid(id))) => Ok((id, rest)),
        (Ok(_), _) => Err(MessageErrorKind::MissingElement.into()),
        (Err(error), id) => Err(ClientMessageError {
            kind: state.classify(&error, id.is_some()),
            reply: id.map_or(ErrorReply::Notice, |id| {
                after_id.error_reply(id.into_boxed_str())
            }),
        }),
    }
}

enum ReadId {
    Valid(SubscriptionId),
    Invalid(Box<str>),
}

impl ReadId {
    fn into_boxed_str(self) -> Box<str> {
        match self {
            Self::Valid(id) => id.into_boxed_str(),
            Self::Invalid(text) => text,
        }
    }
}

#[derive(Default)]
struct State {
    id: Slot<ReadId>,
    error: Slot<MessageErrorKind>,
    filter: FilterState,
    reached_sync_message: Cell<bool>,
}

impl State {
    fn classify(&self, error: &serde_json::Error, has_id: bool) -> MessageErrorKind {
        if let Some(error) = self.error.take() {
            return error;
        }
        if self.reached_sync_message.get() && error.is_data() {
            return MessageErrorKind::InvalidSyncMessage;
        }
        match self.filter.classify(error) {
            FilterError::InvalidJson => MessageErrorKind::InvalidJson,
            error if has_id => MessageErrorKind::Filter(error),
            _ => MessageErrorKind::InvalidSubscriptionId,
        }
    }
}

struct RequestVisitor<'a> {
    after_id: AfterId,
    limits: &'a MessageLimits,
    uint: UintSeed,
    state: &'a State,
}

impl<'a> RequestVisitor<'a> {
    fn filter(&self) -> FilterSeed<'a> {
        FilterSeed {
            limits: &self.limits.filter,
            max_total_values: self.limits.max_total_values,
            uint: self.uint,
            state: &self.state.filter,
        }
    }

    fn fail<E: de::Error>(&self, kind: MessageErrorKind) -> E {
        self.state.error.fail(kind)
    }

    fn read_filters<'de, A: SeqAccess<'de>>(&self, seq: &mut A) -> Result<Vec<Filter>, A::Error> {
        let max = self.limits.max_filters;
        let mut filters = Vec::new();
        while let Some(filter) = seq.next_element_seed(self.filter())? {
            if filters.len() >= max {
                return Err(self.fail(MessageErrorKind::TooManyFilters { max }));
            }
            filters.push(filter);
        }
        if filters.is_empty() {
            return Err(self.fail(MessageErrorKind::MissingElement));
        }
        Ok(filters)
    }

    fn read_sync_message<'de, A: SeqAccess<'de>>(&self, seq: &mut A) -> Result<Vec<u8>, A::Error> {
        self.state.reached_sync_message.set(true);
        seq.next_element_seed(SyncMessageSeed {
            max_bytes: self.limits.max_sync_message_bytes,
            state: self.state,
        })?
        .ok_or_else(|| self.fail(MessageErrorKind::MissingElement))
    }

    fn expect_end<'de, A: SeqAccess<'de>>(&self, seq: &mut A) -> Result<(), A::Error> {
        match seq.next_element::<IgnoredAny>()? {
            Some(_) => Err(self.fail(MessageErrorKind::ExtraElement)),
            None => Ok(()),
        }
    }
}

impl<'de> Visitor<'de> for RequestVisitor<'_> {
    type Value = Rest;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a message array")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        seq.next_element::<IgnoredAny>()?;
        if seq
            .next_element_seed(SubscriptionIdSeed(self.state))?
            .is_none()
        {
            return Err(self.fail(MessageErrorKind::MissingElement));
        }

        let mut rest = Rest::default();
        match self.after_id {
            AfterId::Filters(_) => {
                rest.filters = self.read_filters(&mut seq)?;
                return Ok(rest);
            }
            AfterId::FilterAndSyncMessage => {
                let filter = seq.next_element_seed(self.filter())?;
                let filter = filter.ok_or_else(|| self.fail(MessageErrorKind::MissingElement))?;
                rest.filters.push(filter);
                rest.sync_message = self.read_sync_message(&mut seq)?;
            }
            AfterId::SyncMessage => rest.sync_message = self.read_sync_message(&mut seq)?,
            AfterId::Nothing => {}
        }
        self.expect_end(&mut seq)?;
        Ok(rest)
    }
}

struct SyncMessageSeed<'a> {
    max_bytes: usize,
    state: &'a State,
}

impl<'de> DeserializeSeed<'de> for SyncMessageSeed<'_> {
    type Value = Vec<u8>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Vec<u8>, D::Error> {
        deserializer.deserialize_str(self)
    }
}

impl Visitor<'_> for SyncMessageSeed<'_> {
    type Value = Vec<u8>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a hex string")
    }

    fn visit_str<E: de::Error>(self, text: &str) -> Result<Vec<u8>, E> {
        let max = self.max_bytes;
        if text.len().div_ceil(2) > max {
            return Err(self
                .state
                .error
                .fail(MessageErrorKind::SyncMessageTooLong { max }));
        }
        hex::decode_either_case(text.as_bytes())
            .ok_or_else(|| self.state.error.fail(MessageErrorKind::InvalidSyncMessage))
    }
}

struct SubscriptionIdSeed<'a>(&'a State);

impl<'de> DeserializeSeed<'de> for SubscriptionIdSeed<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_str(self)
    }
}

impl Visitor<'_> for SubscriptionIdSeed<'_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a subscription id")
    }

    fn visit_str<E: de::Error>(self, text: &str) -> Result<(), E> {
        match SubscriptionId::new(text) {
            Ok(id) => {
                self.0.id.set(ReadId::Valid(id));
                Ok(())
            }
            Err(InvalidSubscriptionId) => {
                self.0.id.set(ReadId::Invalid(text.into()));
                Err(self.0.error.fail(MessageErrorKind::InvalidSubscriptionId))
            }
        }
    }
}
