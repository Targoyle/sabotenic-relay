use std::collections::BTreeSet;
use std::fmt::{self, Display, Formatter};
use std::net::IpAddr;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::erasure::Banned;
use crate::moderation::{
    Decision, Key, ListIsFull, MAX_ICON_BYTES, MAX_NAME_BYTES, MAX_REASON_BYTES, Reasons, State,
    blocked_as, is_description, is_one_line,
};

const SUPPORTED_METHODS: &str = "supportedmethods";

#[derive(Debug, Deserialize)]
pub struct Request {
    method: String,
    #[serde(default)]
    params: Vec<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum MethodError {
    #[error("this method is not supported")]
    NotSupported,
    #[error("wrong number of parameters")]
    ParameterCount,
    #[error("the first parameter must be 32 bytes in lowercase hexadecimal")]
    NotAKey,
    #[error("the first parameter must be a kind number between 0 and 65535")]
    NotAKind,
    #[error("the first parameter must be an IP address")]
    NotAnAddress,
    #[error("the first parameter must be a text without control characters, not too long")]
    NotAText,
    #[error("the first parameter must be an http:// or https:// URL")]
    NotAnIconUrl,
    #[error("the reason must be a text without control characters, not too long")]
    NotAReason,
}

type List = fn(&State, &[u16]) -> Value;
type ReadChange = fn(&[Value]) -> Result<Change, MethodError>;

#[derive(Debug, Clone, Copy)]
enum Method {
    List(List),
    Change(ReadChange),
}

#[derive(Debug, Clone)]
pub enum Call {
    SupportedMethods,
    List(List),
    Change(&'static str, Change),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Pubkey(Decision, Key, String),
    Event(Decision, Key, String),
    Kind(Decision, u16),
    BlockIp(IpAddr, String),
    UnblockIp(IpAddr),
    Name(String),
    Description(String),
    Icon(String),
}

const METHODS: &[(&str, Method)] = &[
    ("banpubkey", Method::Change(|p| pubkey(Decision::Ban, p))),
    (
        "unbanpubkey",
        Method::Change(|p| pubkey(Decision::Unban, p)),
    ),
    (
        "listbannedpubkeys",
        Method::List(|state, _| entries("pubkey", &state.pubkeys.banned)),
    ),
    (
        "allowpubkey",
        Method::Change(|p| pubkey(Decision::Allow, p)),
    ),
    (
        "unallowpubkey",
        Method::Change(|p| pubkey(Decision::Unallow, p)),
    ),
    (
        "listallowedpubkeys",
        Method::List(|state, _| entries("pubkey", &state.pubkeys.allowed)),
    ),
    ("banevent", Method::Change(|p| event(Decision::Ban, p))),
    ("unbanevent", Method::Change(|p| event(Decision::Unban, p))),
    (
        "listbannedevents",
        Method::List(|state, _| entries("id", &state.events.banned)),
    ),
    ("allowevent", Method::Change(|p| event(Decision::Allow, p))),
    (
        "unallowevent",
        Method::Change(|p| event(Decision::Unallow, p)),
    ),
    (
        "listallowedevents",
        Method::List(|state, _| entries("id", &state.events.allowed)),
    ),
    ("allowkind", Method::Change(|p| kind(Decision::Allow, p))),
    ("disallowkind", Method::Change(|p| kind(Decision::Ban, p))),
    ("listallowedkinds", Method::List(allowed_kinds)),
    (
        "listdisallowedkinds",
        Method::List(|state, _| state.kinds.banned.keys().copied().collect()),
    ),
    ("blockip", Method::Change(block_ip)),
    ("unblockip", Method::Change(unblock_ip)),
    (
        "listblockedips",
        Method::List(|state, _| entries("ip", &state.blocked_ips)),
    ),
    ("changerelayname", Method::Change(name)),
    ("changerelaydescription", Method::Change(description)),
    ("changerelayicon", Method::Change(icon)),
];

impl Request {
    pub fn call(&self) -> Result<Call, MethodError> {
        let has_no_parameters = self.params.is_empty();
        if self.method == SUPPORTED_METHODS {
            return has_no_parameters
                .then_some(Call::SupportedMethods)
                .ok_or(MethodError::ParameterCount);
        }
        let (name, method) = METHODS
            .iter()
            .find(|(name, _)| *name == self.method)
            .ok_or(MethodError::NotSupported)?;
        match method {
            Method::List(list) => has_no_parameters
                .then_some(Call::List(*list))
                .ok_or(MethodError::ParameterCount),
            Method::Change(read) => read(&self.params).map(|change| Call::Change(name, change)),
        }
    }
}

impl Change {
    pub fn apply(self, state: &mut State) -> Result<(), ListIsFull> {
        match self {
            Self::Pubkey(decision, key, reason) => {
                return state.pubkeys.decide(decision, key, reason);
            }
            Self::Event(decision, key, reason) => {
                return state.events.decide(decision, key, reason);
            }
            Self::Kind(decision, kind) => {
                return state.kinds.decide(decision, kind, String::new());
            }
            Self::BlockIp(address, reason) => return state.block_ip(address, reason),
            Self::UnblockIp(address) => state.unblock_ip(address),
            Self::Name(text) => state.name = unless_empty(text),
            Self::Description(text) => state.description = unless_empty(text),
            Self::Icon(text) => state.icon = unless_empty(text),
        }
        Ok(())
    }

    pub fn newly_banned(&self) -> Option<Banned> {
        match self {
            Self::Pubkey(Decision::Ban, key, _) => Some(Banned::Author(*key)),
            Self::Event(Decision::Ban, key, _) => Some(Banned::Event(*key)),
            _ => None,
        }
    }

    pub fn blocks(&self, address: IpAddr) -> bool {
        matches!(self, Self::BlockIp(blocked, _) if blocked_as(*blocked) == blocked_as(address))
    }
}

impl Display for Change {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pubkey(_, key, _) | Self::Event(_, key, _) => key.fmt(f),
            Self::Kind(_, kind) => kind.fmt(f),
            Self::BlockIp(address, _) | Self::UnblockIp(address) => blocked_as(*address).fmt(f),
            Self::Name(text) | Self::Description(text) | Self::Icon(text) => f.write_str(text),
        }
    }
}

pub fn supported_methods() -> Value {
    METHODS.iter().map(|(name, _)| *name).collect()
}

fn entries<K: Display>(name: &str, list: &Reasons<K>) -> Value {
    list.iter()
        .map(|(key, reason)| match reason.as_str() {
            "" => json!({ name: key.to_string() }),
            reason => json!({ name: key.to_string(), "reason": reason }),
        })
        .collect()
}

fn allowed_kinds(state: &State, configured: &[u16]) -> Value {
    let kinds: BTreeSet<u16> = configured
        .iter()
        .chain(state.kinds.allowed.keys())
        .copied()
        .filter(|kind| !state.kinds.bans(kind))
        .collect();
    kinds.into_iter().collect()
}

fn pubkey(decision: Decision, params: &[Value]) -> Result<Change, MethodError> {
    key_and_reason(params).map(|(key, reason)| Change::Pubkey(decision, key, reason))
}

fn event(decision: Decision, params: &[Value]) -> Result<Change, MethodError> {
    key_and_reason(params).map(|(key, reason)| Change::Event(decision, key, reason))
}

fn kind(decision: Decision, params: &[Value]) -> Result<Change, MethodError> {
    only(params)?
        .as_u64()
        .and_then(|kind| u16::try_from(kind).ok())
        .map(|kind| Change::Kind(decision, kind))
        .ok_or(MethodError::NotAKind)
}

fn block_ip(params: &[Value]) -> Result<Change, MethodError> {
    let (address, reason) = with_reason(params)?;
    Ok(Change::BlockIp(ip_address(address)?, reason))
}

fn unblock_ip(params: &[Value]) -> Result<Change, MethodError> {
    ip_address(only(params)?).map(Change::UnblockIp)
}

fn name(params: &[Value]) -> Result<Change, MethodError> {
    text(params, |text| is_one_line(text, MAX_NAME_BYTES)).map(Change::Name)
}

fn description(params: &[Value]) -> Result<Change, MethodError> {
    text(params, is_description).map(Change::Description)
}

fn icon(params: &[Value]) -> Result<Change, MethodError> {
    let url = text(params, |text| is_one_line(text, MAX_ICON_BYTES))?;
    let is_accepted = url.is_empty()
        || ["https://", "http://"]
            .iter()
            .any(|scheme| url.starts_with(scheme));
    is_accepted
        .then_some(Change::Icon(url))
        .ok_or(MethodError::NotAnIconUrl)
}

fn only(params: &[Value]) -> Result<&Value, MethodError> {
    match params {
        [value] => Ok(value),
        _ => Err(MethodError::ParameterCount),
    }
}

fn with_reason(params: &[Value]) -> Result<(&Value, String), MethodError> {
    match params {
        [value] | [value, Value::Null] => Ok((value, String::new())),
        [value, Value::String(reason)] if is_one_line(reason, MAX_REASON_BYTES) => {
            Ok((value, reason.clone()))
        }
        [_, _] => Err(MethodError::NotAReason),
        _ => Err(MethodError::ParameterCount),
    }
}

fn key_and_reason(params: &[Value]) -> Result<(Key, String), MethodError> {
    let (key, reason) = with_reason(params)?;
    let key = key
        .as_str()
        .and_then(Key::from_hex)
        .ok_or(MethodError::NotAKey)?;
    Ok((key, reason))
}

fn ip_address(value: &Value) -> Result<IpAddr, MethodError> {
    value
        .as_str()
        .and_then(|text| text.parse().ok())
        .ok_or(MethodError::NotAnAddress)
}

fn text(params: &[Value], is_accepted: impl Fn(&str) -> bool) -> Result<String, MethodError> {
    match only(params)? {
        Value::String(text) if is_accepted(text) => Ok(text.clone()),
        _ => Err(MethodError::NotAText),
    }
}

fn unless_empty(text: String) -> Option<String> {
    (!text.is_empty()).then_some(text)
}
