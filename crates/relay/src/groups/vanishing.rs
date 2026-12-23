use std::sync::Arc;

use sabotenic_proto::{Event, Pubkey};
use sabotenic_store::{LedgerEntry, StoreError};

use super::group::MembershipChange;
use super::{Change, Group, GroupId, Registry, ledger};

impl Registry {
    fn groups_changed_by_vanishing<'a>(
        &'a self,
        pubkey: &'a Pubkey,
        until: u64,
    ) -> impl Iterator<Item = (&'a GroupId, Group)> + 'a {
        let groups = self.groups.iter();
        groups.filter_map(move |(id, group)| Some((id, group.without_vanished(pubkey, until)?)))
    }

    pub fn decide_vanishing(&self, request: &Event, now: u64) -> Change {
        let next = self
            .groups_changed_by_vanishing(&request.pubkey, request.created_at)
            .map(|(id, group)| (id.clone(), Some(group)))
            .collect();
        self.change_with(request, now, next, MembershipChange::ByVanishing)
    }

    pub(super) fn forget_vanished(
        &mut self,
        vanished_until: impl Fn(&Pubkey) -> Result<Option<u64>, StoreError>,
    ) -> Result<Vec<LedgerEntry>, StoreError> {
        let mut entries = Vec::new();
        for (id, group) in &mut self.groups {
            let inviters = group.invites.values().map(|invite| &invite.author);
            let mut next: Option<Group> = None;
            for pubkey in group.members.keys().chain(inviters) {
                if let Some(until) = vanished_until(pubkey)? {
                    let latest = next.as_ref().unwrap_or(group);
                    next = latest.without_vanished(pubkey, until).or(next);
                }
            }
            if let Some(next) = next {
                entries.extend(ledger::differences(id, group, &next));
                *group = Arc::new(next);
            }
        }
        Ok(entries)
    }

    pub(super) fn groups_left_by_vanishing(&self, pubkey: &Pubkey) -> impl Iterator<Item = &Group> {
        let groups = self.groups.values().map(Arc::as_ref);
        groups.filter(move |group| {
            let mut invites = group.invites.values();
            group.is_member(pubkey) || invites.any(|invite| invite.author == *pubkey)
        })
    }
}
