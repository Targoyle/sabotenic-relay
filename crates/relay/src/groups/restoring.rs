use std::ops::ControlFlow;
use std::sync::Arc;

use sabotenic_proto::{EventView, Filter, Pubkey};
use sabotenic_store::{Store, StoreError};

use super::ledger::LedgerReader;
use super::{
    KIND_CREATE_GROUP, KIND_CREATE_INVITE, KIND_DELETE_GROUP, KIND_EDIT_METADATA, KIND_PUT_USER,
    KIND_REMOVE_USER, KIND_UPDATE_PINS, Registry, STATE_KINDS, State,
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

impl Registry {
    pub fn restored_from(
        store: &Store,
        settings: Groups,
        relay_pubkey: Pubkey,
        operators: impl IntoIterator<Item = Pubkey>,
        now: u64,
    ) -> Result<Self, StoreError> {
        let mut registry = Self::new(settings, operators);
        let snapshot = store.snapshot()?;
        let mut reader = LedgerReader::new(&mut registry, now);
        for row in snapshot.ledger()? {
            reader.read(row?);
        }
        reader.finish();
        let forgotten = registry.forget_vanished(|pubkey| snapshot.vanished_until(pubkey))?;
        if let Err(error) = store.write_ledger(&forgotten) {
            tracing::error!(%error, "cannot remove vanished users from the recorded groups");
        }
        let states = Filter {
            authors: Some(vec![relay_pubkey]),
            kinds: Some(STATE_KINDS.collect()),
            ..Filter::default()
        };
        store.query_all(vec![states], now, |record| {
            let mut identifiers = record.indexed_tags().filter(|(name, _)| *name == b'd');
            if let Some((_, id)) = identifiers.next()
                && let Ok(id) = std::str::from_utf8(id)
            {
                registry.note_published(id, record.created_at(), now);
            }
            ControlFlow::Continue(())
        })?;
        Ok(registry)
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
