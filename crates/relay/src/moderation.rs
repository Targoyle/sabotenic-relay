mod file;
mod key;
mod state;
#[cfg(test)]
mod tests;

use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock, RwLockReadGuard};

use sabotenic_proto::{Event, Pubkey};

use self::file::StateFile;
pub use self::file::StateFileError;
pub use self::key::Key;
pub use self::state::{
    Decision, ListIsFull, MAX_ICON_BYTES, MAX_NAME_BYTES, MAX_REASON_BYTES, Reasons, State,
    blocked_as, is_description, is_one_line,
};
use crate::client_address::Source;
use crate::config::Config;
use crate::info::relay_information;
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
pub struct Moderation {
    base: Config,
    relay_pubkey: Option<Pubkey>,
    file: Option<StateFile>,
    judges_events: AtomicBool,
    live: RwLock<Live>,
    one_change_at_a_time: Mutex<()>,
}

#[derive(Debug)]
struct Live {
    state: State,
    information: Arc<[u8]>,
}

impl Live {
    fn new(
        base: &Config,
        relay_pubkey: Option<&Pubkey>,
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

    pub fn open(config: &Config) -> Result<Self, ModerationError> {
        Self::open_as(config, None)
    }

    pub fn open_as(config: &Config, relay_pubkey: Option<Pubkey>) -> Result<Self, ModerationError> {
        let file = state_file(config);
        let mut state = State::default();
        if let Some(file) = &file {
            match file.load()? {
                Some(saved) => state = saved,
                None if config.nips.nip86 => file.create(&state)?,
                None => {}
            }
        }
        let moderation = Self {
            base: config.clone(),
            relay_pubkey,
            file,
            judges_events: AtomicBool::new(false),
            live: RwLock::new(Live::new(config, relay_pubkey.as_ref(), state)?),
            one_change_at_a_time: Mutex::new(()),
        };
        moderation.note_what_is_judged();
        Ok(moderation)
    }

    pub fn information(&self) -> Arc<[u8]> {
        Arc::clone(&self.live().information)
    }

    pub fn last_authorized_at(&self) -> u64 {
        self.live().state.last_authorized_at
    }

    pub fn configured_kinds(&self) -> &[u16] {
        &self.base.limits.allowed_kinds
    }

    pub fn read<T>(&self, read: impl FnOnce(&State) -> T) -> T {
        read(&self.live().state)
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
        let next = Live::new(&self.base, self.relay_pubkey.as_ref(), state)
            .map_err(ModerationError::from)?;
        if let Some(file) = &self.file {
            file.save(&next.state).map_err(ModerationError::from)?;
        }
        let mut live = self.live.write().unwrap_or_else(PoisonError::into_inner);
        let previous = std::mem::replace(&mut *live, next);
        drop(live);
        drop(previous);
        self.note_what_is_judged();
        Ok(changed)
    }

    pub fn blocks(&self, source: Source) -> bool {
        let is_blocked = |address: IpAddr| self.live().state.blocks_ip(address);
        source.address().is_some_and(is_blocked)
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
        } else if self.only_allowed_pubkeys_can_write() && !pubkeys.allows(&author) {
            Some(EventRefusal::PubkeyNotAllowed)
        } else if kinds.bans(&event.kind) {
            Some(EventRefusal::KindNotAllowed)
        } else if kinds.allows(&event.kind) {
            None
        } else {
            refuse_kind_not_configured(configured_kinds, event.kind)
        }
    }

    fn only_allowed_pubkeys_can_write(&self) -> bool {
        self.base.management.only_allowed_pubkeys_can_write
    }

    fn live(&self) -> RwLockReadGuard<'_, Live> {
        self.live.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn note_what_is_judged(&self) {
        let is_restricted = self.only_allowed_pubkeys_can_write();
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
