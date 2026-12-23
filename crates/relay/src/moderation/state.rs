use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv6Addr};

use serde::{Deserialize, Serialize};

use super::key::Key;
use super::membership::{MAX_CLAIMS, MAX_ROLES, Membership};

pub const MAX_ENTRIES_PER_LIST: usize = 10_000;
pub const MAX_REASON_BYTES: usize = 512;
pub const MAX_NAME_BYTES: usize = 256;
pub const MAX_DESCRIPTION_BYTES: usize = 8 * 1024;
pub const MAX_ICON_BYTES: usize = 1024;
const CURRENT_VERSION: u32 = 1;
const IPV6_INTERFACE_BITS: u32 = 64;

pub type Reasons<K> = BTreeMap<K, String>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("this list already has {MAX_ENTRIES_PER_LIST} entries")]
pub struct ListIsFull;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InvalidState {
    #[error("unknown version {0}")]
    Version(u32),
    #[error("`{0}` has the same entry in `banned` and `allowed`")]
    Contradiction(&'static str),
    #[error("a list has more than {MAX_ENTRIES_PER_LIST} entries")]
    TooManyEntries,
    #[error("a text is too long or has control characters")]
    Text,
    #[error(
        "`membership` has more than {MAX_ROLES} roles, or a role has an invalid id, label, description, or color"
    )]
    Roles,
    #[error("`membership` has more than {MAX_CLAIMS} invite codes")]
    Claims,
    #[error(
        "`membership` gives {0} too many roles, unknown roles, or roles without being in `pubkeys.allowed`"
    )]
    Assignment(Key),
    #[error("blocked address {0} must be written as {network}", network = blocked_as(*.0))]
    Address(IpAddr),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Ban,
    Unban,
    Allow,
    Unallow,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Decisions<K: Ord> {
    pub banned: Reasons<K>,
    pub allowed: Reasons<K>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct State {
    version: u32,
    pub last_authorized_at: u64,
    pub name: Option<String>,
    pub description: Option<String>,
    pub icon: Option<String>,
    pub pubkeys: Decisions<Key>,
    pub events: Decisions<Key>,
    pub kinds: Decisions<u16>,
    pub blocked_ips: Reasons<IpAddr>,
    #[serde(default, skip_serializing_if = "Membership::is_empty")]
    pub membership: Membership,
}

impl Default for State {
    fn default() -> Self {
        Self {
            version: CURRENT_VERSION,
            last_authorized_at: 0,
            name: None,
            description: None,
            icon: None,
            pubkeys: Decisions::default(),
            events: Decisions::default(),
            kinds: Decisions::default(),
            blocked_ips: Reasons::new(),
            membership: Membership::default(),
        }
    }
}

impl<K: Ord> Decisions<K> {
    pub fn decide(&mut self, decision: Decision, key: K, reason: String) -> Result<(), ListIsFull> {
        match decision {
            Decision::Unban => drop(self.banned.remove(&key)),
            Decision::Unallow => drop(self.allowed.remove(&key)),
            Decision::Ban => {
                self.allowed.remove(&key);
                add(&mut self.banned, key, reason)?;
            }
            Decision::Allow => {
                self.banned.remove(&key);
                add(&mut self.allowed, key, reason)?;
            }
        }
        Ok(())
    }

    pub fn bans(&self, key: &K) -> bool {
        self.banned.contains_key(key)
    }

    pub fn allows(&self, key: &K) -> bool {
        self.allowed.contains_key(key)
    }

    pub fn is_empty(&self) -> bool {
        self.banned.is_empty() && self.allowed.is_empty()
    }

    fn check(&self, name: &'static str) -> Result<(), InvalidState> {
        if self.banned.keys().any(|key| self.allows(key)) {
            return Err(InvalidState::Contradiction(name));
        }
        check_reasons(&self.banned)?;
        check_reasons(&self.allowed)
    }
}

impl State {
    pub fn block_ip(&mut self, address: IpAddr, reason: String) -> Result<(), ListIsFull> {
        add(&mut self.blocked_ips, blocked_as(address), reason)
    }

    pub fn unblock_ip(&mut self, address: IpAddr) {
        self.blocked_ips.remove(&blocked_as(address));
    }

    pub fn blocks_ip(&self, address: IpAddr) -> bool {
        self.blocked_ips.contains_key(&blocked_as(address))
    }

    pub fn check(&self) -> Result<(), InvalidState> {
        if self.version != CURRENT_VERSION {
            return Err(InvalidState::Version(self.version));
        }
        self.pubkeys.check("pubkeys")?;
        self.events.check("events")?;
        self.kinds.check("kinds")?;
        check_reasons(&self.blocked_ips)?;
        self.membership.check(&self.pubkeys.allowed)?;
        if let Some(ip) = self.blocked_ips.keys().find(|ip| blocked_as(**ip) != **ip) {
            return Err(InvalidState::Address(*ip));
        }
        let are_valid = [(&self.name, MAX_NAME_BYTES), (&self.icon, MAX_ICON_BYTES)]
            .into_iter()
            .all(|(text, max)| text.as_deref().is_none_or(|text| is_one_line(text, max)))
            && self.description.as_deref().is_none_or(is_description);
        are_valid.then_some(()).ok_or(InvalidState::Text)
    }
}

pub fn blocked_as(address: IpAddr) -> IpAddr {
    match address.to_canonical() {
        IpAddr::V6(address) => {
            let network = address.to_bits() >> IPV6_INTERFACE_BITS << IPV6_INTERFACE_BITS;
            Ipv6Addr::from_bits(network).into()
        }
        address => address,
    }
}

pub fn is_one_line(text: &str, max_bytes: usize) -> bool {
    text.len() <= max_bytes && !text.contains(char::is_control)
}

pub fn is_description(text: &str) -> bool {
    let is_refused = |c: char| c.is_control() && c != '\n';
    text.len() <= MAX_DESCRIPTION_BYTES && !text.contains(is_refused)
}

fn check_reasons<K>(list: &Reasons<K>) -> Result<(), InvalidState> {
    if list.len() > MAX_ENTRIES_PER_LIST {
        return Err(InvalidState::TooManyEntries);
    }
    list.values()
        .all(|reason| is_one_line(reason, MAX_REASON_BYTES))
        .then_some(())
        .ok_or(InvalidState::Text)
}

fn add<K: Ord>(list: &mut Reasons<K>, key: K, reason: String) -> Result<(), ListIsFull> {
    if list.len() >= MAX_ENTRIES_PER_LIST && !list.contains_key(&key) {
        return Err(ListIsFull);
    }
    list.insert(key, reason);
    Ok(())
}
