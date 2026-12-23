mod file;
mod key;
mod membership;
mod state;
#[cfg(test)]
mod tests;

use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock, RwLockReadGuard};

use sabotenic_proto::{Event, Pubkey};
use sabotenic_store::{Store, StoreError};

use self::file::StateFile;
pub use self::file::StateFileError;
pub use self::key::Key;
pub use self::membership::{Claim, Role, StateChangeError, is_role_id};
pub use self::state::{
    Decision, MAX_ICON_BYTES, MAX_NAME_BYTES, MAX_REASON_BYTES, Reasons, State, blocked_as,
    is_description, is_one_line,
};
use crate::client_address::Source;
use crate::config::Config;
use crate::info::relay_information;
use crate::membership::{announcements_at_start, announcements_between};
use crate::publisher::{Draft, Publisher};
use crate::refused_events::EventRefusal;

#[derive(Debug, thiserror::Error)]
pub enum ModerationError {
    #[error(transparent)]
    File(#[from] StateFileError),
    #[error("cannot build the relay information: {0}")]
    Information(#[from] serde_json::Error),
}

#[derive(Debug, thiserror::Error)]
pub enum ChangeError<R> {
    #[error("{0}")]
    Refused(R),
    #[error("{0}")]
    NotSaved(#[from] ModerationError),
}

#[derive(Debug)]
pub struct Identity {
    pub pubkey: Pubkey,
    pub publisher: Publisher,
}

#[derive(Debug)]
pub struct Moderation {
    base: Config,
    identity: Option<Identity>,
    file: Option<StateFile>,
    rules: Arc<Rules>,
    one_change_at_a_time: Mutex<()>,
}

#[derive(Debug)]
pub struct Rules {
    configured_kinds: Vec<u16>,
    only_allowed_pubkeys_can_write: bool,
    judges_events: AtomicBool,
    live: RwLock<Live>,
}

#[derive(Debug)]
struct Live {
    state: State,
    information: Arc<[u8]>,
}

impl Live {
    fn new(
        base: &Config,
        identity: Option<&Identity>,
        state: State,
    ) -> Result<Self, serde_json::Error> {
        let mut config = base.clone();
        for (item, change) in [
            (&mut config.info.name, &state.name),
            (&mut config.info.description, &state.description),
            (&mut config.info.icon, &state.icon),
        ] {
            if let Some(change) = change {
                item.clone_from(change);
            }
        }
        let relay_pubkey = identity.map(|identity| &identity.pubkey);
        let information = relay_information(&config, relay_pubkey)?.into();
        Ok(Self { state, information })
    }
}

impl Moderation {
    pub fn check_file(config: &Config) -> Result<(), StateFileError> {
        match state_file(config) {
            Some(file) => file.load().map(drop),
            None => Ok(()),
        }
    }

    pub fn open(config: &Config, identity: Option<Identity>) -> Result<Self, ModerationError> {
        let file = state_file(config);
        let mut state = State::default();
        if let Some(file) = &file {
            match file.load()? {
                Some(saved) => state = saved,
                None if config.nips.nip86 || config.nips.nip43 => file.create(&state)?,
                None => {}
            }
        }
        let live = Live::new(config, identity.as_ref(), state)?;
        let rules = Rules {
            configured_kinds: config.limits.allowed_kinds.clone(),
            only_allowed_pubkeys_can_write: config.management.only_allowed_pubkeys_can_write,
            judges_events: AtomicBool::new(false),
            live: RwLock::new(live),
        };
        rules.note_what_is_judged();
        Ok(Self {
            base: config.clone(),
            identity,
            file,
            rules: Arc::new(rules),
            one_change_at_a_time: Mutex::new(()),
        })
    }

    pub fn rules(&self) -> Arc<Rules> {
        Arc::clone(&self.rules)
    }

    pub fn information(&self) -> Arc<[u8]> {
        Arc::clone(&self.rules.live().information)
    }

    pub fn last_authorized_at(&self) -> u64 {
        self.rules.live().state.last_authorized_at
    }

    pub fn configured_kinds(&self) -> &[u16] {
        self.rules.configured_kinds()
    }

    pub fn read<T>(&self, read: impl FnOnce(&State) -> T) -> T {
        self.rules.read(read)
    }

    pub fn change<T, R>(
        &self,
        change: impl FnOnce(&mut State) -> Result<T, R>,
    ) -> Result<T, ChangeError<R>> {
        let _until_published = self
            .one_change_at_a_time
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut state = self.read(State::clone);
        let changed = change(&mut state).map_err(ChangeError::Refused)?;
        let next =
            Live::new(&self.base, self.identity.as_ref(), state).map_err(ModerationError::from)?;
        if let Some(file) = &self.file {
            file.save(&next.state).map_err(ModerationError::from)?;
        }
        let announcements = self.announcements_of(&next.state);
        self.rules.replace(next);
        self.publish(announcements);
        Ok(changed)
    }

    pub fn is_relay(&self, pubkey: &Key) -> bool {
        let identity = self.identity.as_ref();
        identity.is_some_and(|identity| Key::from(identity.pubkey) == *pubkey)
    }

    pub fn has_membership(&self) -> bool {
        self.base.nips.nip43
    }

    pub fn announce_at_start(&self, store: &Store, now: u64) -> Result<(), StoreError> {
        if let Some(Identity { pubkey, .. }) = self.announcer() {
            let state = self.read(State::clone);
            self.publish(announcements_at_start(pubkey, &state, store, now)?);
        }
        Ok(())
    }

    fn announcer(&self) -> Option<&Identity> {
        self.identity.as_ref().filter(|_| self.has_membership())
    }

    fn announcements_of(&self, next: &State) -> Vec<Draft> {
        self.announcer().map_or_else(Vec::new, |identity| {
            self.read(|current| announcements_between(&identity.pubkey, current, next))
        })
    }

    fn publish(&self, drafts: Vec<Draft>) {
        if let Some(Identity { publisher, .. }) = self.announcer() {
            for draft in drafts {
                publisher.publish(draft);
            }
        }
    }

    pub fn blocks(&self, source: Source) -> bool {
        let is_blocked = |address: IpAddr| self.read(|state| state.blocks_ip(address));
        source.address().is_some_and(is_blocked)
    }

    pub fn refuse(&self, configured_kinds: &[u16], event: &Event) -> Option<EventRefusal> {
        self.rules.refuse(configured_kinds, event)
    }
}

impl Rules {
    pub fn configured_kinds(&self) -> &[u16] {
        &self.configured_kinds
    }

    pub fn read<T>(&self, read: impl FnOnce(&State) -> T) -> T {
        read(&self.live().state)
    }

    pub fn refuse(&self, configured_kinds: &[u16], event: &Event) -> Option<EventRefusal> {
        if !self.judges_events.load(Ordering::Acquire) {
            return refuse_kind_not_configured(configured_kinds, event.kind);
        }
        let live = self.live();
        let State {
            pubkeys,
            events,
            kinds,
            ..
        } = &live.state;
        let (id, author) = (Key::from(event.id), Key::from(event.pubkey));
        if events.bans(&id) {
            Some(EventRefusal::EventBanned)
        } else if events.allows(&id) {
            None
        } else if pubkeys.bans(&author) {
            Some(EventRefusal::PubkeyBanned)
        } else if self.only_allowed_pubkeys_can_write && !pubkeys.allows(&author) {
            Some(EventRefusal::PubkeyNotAllowed)
        } else if kinds.bans(&event.kind) {
            Some(EventRefusal::KindNotAllowed)
        } else if kinds.allows(&event.kind) {
            None
        } else {
            refuse_kind_not_configured(configured_kinds, event.kind)
        }
    }

    fn replace(&self, next: Live) {
        let mut live = self.live.write().unwrap_or_else(PoisonError::into_inner);
        let previous = std::mem::replace(&mut *live, next);
        drop(live);
        drop(previous);
        self.note_what_is_judged();
    }

    fn live(&self) -> RwLockReadGuard<'_, Live> {
        self.live.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn note_what_is_judged(&self) {
        let is_restricted = self.only_allowed_pubkeys_can_write;
        let (has_rules, has_writers) = self.read(|state| {
            let has_rules = !state.pubkeys.banned.is_empty()
                || !state.events.is_empty()
                || !state.kinds.is_empty();
            (has_rules, !state.pubkeys.allowed.is_empty())
        });
        self.judges_events
            .store(is_restricted || has_rules, Ordering::Release);
        if is_restricted && !has_writers {
            tracing::warn!(
                "management.only_allowed_pubkeys_can_write is true, but no public key is allowed; every event is refused"
            );
        }
    }
}

fn state_file(config: &Config) -> Option<StateFile> {
    let path = &config.management.state_file;
    (!path.as_os_str().is_empty()).then(|| StateFile::at(path))
}

fn refuse_kind_not_configured(configured_kinds: &[u16], kind: u16) -> Option<EventRefusal> {
    (!configured_kinds.is_empty() && !configured_kinds.contains(&kind))
        .then_some(EventRefusal::KindNotAllowed)
}
