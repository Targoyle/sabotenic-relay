use std::fmt;

use serde::de::{self, DeserializeSeed, Deserializer, IgnoredAny, SeqAccess, Visitor};

use super::{InvalidSubscriptionId, RelayMessage, SubscriptionId};
use crate::de::{Slot, UintSeed};
use crate::event::{Event, EventError, EventLimits, Id, salvage_id};
use crate::filter::{Filter, FilterError, FilterLimits, FilterSeed, FilterState};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageLimits {
    pub max_bytes: usize,
    pub max_filters: usize,
    pub max_total_values: usize,
    pub event: EventLimits,
    pub filter: FilterLimits,
}

impl Default for MessageLimits {
    fn default() -> Self {
        Self {
            max_bytes: 256 * 1024,
            max_filters: 32,
            max_total_values: 5_000,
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
        let request = |after_id| parse_request(message, after_id, limits);
        match label {
            "EVENT" => parse_event(rest, limits).map(Self::Event),
            "AUTH" => parse_event(rest, limits).map(Self::Auth),
            "REQ" => request(AfterId::Filters(RequestKind::Req)).map(Self::Req),
            "COUNT" => request(AfterId::Filters(RequestKind::Count)).map(Self::Count),
            "CLOSE" => request(AfterId::Nothing).map(|request| Self::Close(request.id)),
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
    Nothing,
}

fn parse_request(
    message: &str,
    after_id: AfterId,
    limits: &MessageLimits,
) -> Result<Request, ClientMessageError> {
    UintSeed::read_with_fallback(
        |uint| parse_request_with(uint, message, after_id, limits),
        |error| match error.kind {
            MessageErrorKind::InvalidJson => true,
            MessageErrorKind::Filter(error) => error.may_come_from_integer(),
            _ => false,
        },
    )
}

fn parse_request_with(
    uint: UintSeed,
    message: &str,
    after_id: AfterId,
    limits: &MessageLimits,
) -> Result<Request, ClientMessageError> {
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
        (Ok(filters), Some(ReadId::Valid(id))) => Ok(Request { id, filters }),
        (Ok(_), _) => Err(MessageErrorKind::MissingElement.into()),
        (Err(error), id) => Err(ClientMessageError {
            kind: state.classify(&error, id.is_some()),
            reply: match (after_id, id) {
                (AfterId::Filters(request), Some(id)) => ErrorReply::Closed {
                    request,
                    subscription_id: id.into_boxed_str(),
                },
                _ => ErrorReply::Notice,
            },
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
}

impl State {
    fn classify(&self, error: &serde_json::Error, has_id: bool) -> MessageErrorKind {
        if let Some(error) = self.error.take() {
            return error;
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

impl<'de> Visitor<'de> for RequestVisitor<'_> {
    type Value = Vec<Filter>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a message array")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let fail = |kind| self.state.error.fail(kind);
        seq.next_element::<IgnoredAny>()?;
        if seq
            .next_element_seed(SubscriptionIdSeed(self.state))?
            .is_none()
        {
            return Err(fail(MessageErrorKind::MissingElement));
        }

        let mut filters = Vec::new();
        if self.after_id == AfterId::Nothing {
            if seq.next_element::<IgnoredAny>()?.is_some() {
                return Err(fail(MessageErrorKind::ExtraElement));
            }
            return Ok(filters);
        }

        let max = self.limits.max_filters;
        while let Some(filter) = seq.next_element_seed(FilterSeed {
            limits: &self.limits.filter,
            max_total_values: self.limits.max_total_values,
            uint: self.uint,
            state: &self.state.filter,
        })? {
            if filters.len() >= max {
                return Err(fail(MessageErrorKind::TooManyFilters { max }));
            }
            filters.push(filter);
        }
        if filters.is_empty() {
            return Err(fail(MessageErrorKind::MissingElement));
        }
        Ok(filters)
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
