use std::ops::ControlFlow;
use std::sync::Arc;

use sabotenic_proto::{EventView, Filter, Pubkey};
use sabotenic_store::{Snapshot, Store, StoreError};

use super::ledger::{LedgerError, LedgerReader};
use super::{
    KIND_CREATE_GROUP, KIND_CREATE_INVITE, KIND_DELETE_GROUP, KIND_EDIT_METADATA,
    KIND_GROUP_METADATA, KIND_PUT_USER, KIND_REMOVE_USER, KIND_UPDATE_PINS, Registry, STATE_KINDS,
    State,
};
use crate::config::Groups;

pub const KINDS_KEPT_BY_AUTHORS_REQUESTS: [u16; 7] = [
    KIND_PUT_USER,
    KIND_REMOVE_USER,
    KIND_EDIT_METADATA,
    KIND_CREATE_GROUP,
    KIND_DELETE_GROUP,
    KIND_CREATE_INVITE,
    KIND_UPDATE_PINS,
];

#[derive(Debug, thiserror::Error)]
pub enum RestoreError {
    #[error("cannot read the recorded groups: {0}")]
    Store(#[from] StoreError),
    #[error("cannot read a row of the group ledger: {0}")]
    Ledger(#[from] LedgerError),
    #[error(
        "the database has the state of the group {0:?} signed by this relay, but the group ledger does not have the group, so its members are unknown; use a copy of the original database files instead of imported events"
    )]
    NotInLedger(String),
    #[error(
        "nips.nip29 is false, but the database has private groups, hidden groups or invite codes, and everyone could read them; set nips.nip29 to true, or set groups.expose_when_disabled to true to allow this"
    )]
    WouldExpose,
}

pub fn refuse_to_expose_groups(store: &Store, now: u64) -> Result<(), RestoreError> {
    let mut registry = Registry::new(Groups::default(), []);
    registry.read_ledger(&store.snapshot()?, now)?;
    match registry.has_events_not_for_everyone() {
        true => Err(RestoreError::WouldExpose),
        false => Ok(()),
    }
}

impl Registry {
    pub fn restored_from(
        store: &Store,
        settings: Groups,
        relay_pubkey: Pubkey,
        operators: impl IntoIterator<Item = Pubkey>,
        now: u64,
    ) -> Result<Self, RestoreError> {
        let mut registry = Self::new(settings, operators);
        let snapshot = store.snapshot()?;
        registry.read_ledger(&snapshot, now)?;
        let forgotten = registry.forget_vanished(|pubkey| snapshot.vanished_until(pubkey))?;
        if let Err(error) = store.write_ledger(&forgotten) {
            tracing::error!(%error, "cannot remove vanished users from the recorded groups");
        }
        let states = Filter {
            authors: Some(vec![relay_pubkey]),
            kinds: Some(STATE_KINDS.collect()),
            ..Filter::default()
        };
        let mut unknown = None;
        store.query_all(vec![states], now, |record| {
            let mut identifiers = record.indexed_tags().filter(|(name, _)| *name == b'd');
            if let Some((_, id)) = identifiers.next()
                && let Ok(id) = std::str::from_utf8(id)
            {
                registry.note_published(id, record.created_at(), now);
                if record.kind() == KIND_GROUP_METADATA && !registry.has_recorded(id) {
                    unknown = Some(id.to_owned());
                    return ControlFlow::Break(());
                }
            }
            ControlFlow::Continue(())
        })?;
        match unknown {
            Some(id) => Err(RestoreError::NotInLedger(id)),
            None => Ok(registry),
        }
    }

    fn read_ledger(&mut self, snapshot: &Snapshot<'_>, now: u64) -> Result<(), RestoreError> {
        let mut reader = LedgerReader::new(self, now);
        for row in snapshot.ledger()? {
            reader.read(row?)?;
        }
        Ok(reader.finish()?)
    }

    fn has_recorded(&self, id: &str) -> bool {
        self.groups.contains_key(id) || self.deletions.contains_key(id)
    }

    pub fn renewed_states(&mut self, now: u64) -> Vec<State> {
        let mut states = Vec::new();
        for (id, group) in &mut self.groups {
            let created_at = group.published_at.saturating_add(1).max(now);
            Arc::make_mut(group).published_at = created_at;
            let kinds = group.all_state_kinds().into_iter();
            states.extend(kinds.map(|kind| State {
                created_at,
                kind,
                id: id.clone(),
                group: Arc::clone(group),
            }));
        }
        states
    }

    pub(super) fn note_published(&mut self, id: &str, created_at: u64, now: u64) {
        if let Some(group) = self.groups.get_mut(id) {
            Arc::make_mut(group).note_published(created_at, now);
        }
    }
}
