use sabotenic_proto::{EventView, Pubkey};
use sabotenic_store::Visibility;

use super::{
    Group, KIND_CREATE_INVITE, KIND_DELETE_GROUP, KIND_JOIN_REQUEST, Registry, STATE_KINDS,
    is_management_kind,
};

const GROUP_TAG: u8 = b'h';
const IDENTIFIER_TAG: u8 = b'd';
const KINDS_NOT_FOR_ALL_MEMBERS: [u16; 2] = [KIND_CREATE_INVITE, KIND_JOIN_REQUEST];

impl Group {
    fn is_for_members_only(&self) -> bool {
        self.metadata.is_private || self.metadata.is_hidden
    }

    fn has_member_among(&self, readers: &[Pubkey]) -> bool {
        readers.iter().any(|reader| self.is_member(reader))
    }

    fn has_admin_among(&self, readers: &[Pubkey]) -> bool {
        readers.iter().any(|reader| self.roles_of(reader).is_admin)
    }
}

impl Registry {
    pub fn can_read(&self, readers: &[Pubkey], event: &impl EventView) -> bool {
        let (kind, author) = (event.kind(), event.pubkey());
        event
            .indexed_tags()
            .all(|tag| self.can_read_tag(readers, kind, author, tag))
    }

    pub fn can_read_tag(
        &self,
        readers: &[Pubkey],
        kind: u16,
        author: &Pubkey,
        (name, value): (u8, &[u8]),
    ) -> bool {
        let is_state = STATE_KINDS.contains(&kind);
        let id = std::str::from_utf8(value).ok();
        match name {
            IDENTIFIER_TAG if is_state => id.is_some_and(|id| self.can_read_state(readers, id)),
            GROUP_TAG => id.is_none_or(|id| self.can_read_in_group(readers, kind, author, id)),
            _ => true,
        }
    }

    pub fn requires_known_author(&self, id: &str) -> bool {
        self.group(id).is_none_or(Group::is_for_members_only)
    }

    pub(super) fn has_events_not_for_everyone(&self) -> bool {
        let removed = self.being_removed.values().flatten();
        let mut groups = self.groups.values().chain(removed);
        groups.any(|group| group.is_for_members_only() || !group.invites.is_empty())
    }

    fn has_operator_among(&self, readers: &[Pubkey]) -> bool {
        readers.iter().any(|reader| self.operators.contains(reader))
    }

    fn can_read_state(&self, readers: &[Pubkey], id: &str) -> bool {
        self.group(id).is_some_and(|group| {
            !group.metadata.is_hidden
                || group.has_member_among(readers)
                || self.has_operator_among(readers)
        })
    }

    fn can_read_in_group(&self, readers: &[Pubkey], kind: u16, author: &Pubkey, id: &str) -> bool {
        if let Some(group) = self.group(id) {
            return match kind {
                KIND_DELETE_GROUP => readers.contains(author) || self.has_operator_among(readers),
                _ => self.shows(group, readers, kind, author),
            };
        }
        match self.being_removed.get(id) {
            Some(removed) => {
                kind == KIND_DELETE_GROUP
                    && removed
                        .as_deref()
                        .is_some_and(|group| self.shows(group, readers, kind, author))
            }
            None if is_management_kind(kind) => readers.contains(author),
            None => !self.deletions.contains_key(id),
        }
    }

    fn shows(&self, group: &Group, readers: &[Pubkey], kind: u16, author: &Pubkey) -> bool {
        let is_for_admins = KINDS_NOT_FOR_ALL_MEMBERS.contains(&kind);
        let is_own_request = kind == KIND_JOIN_REQUEST && readers.contains(author);
        let is_shown = match is_for_admins {
            true => is_own_request || group.has_admin_among(readers),
            false => !group.is_for_members_only() || group.has_member_among(readers),
        };
        is_shown || self.has_operator_among(readers)
    }

    pub fn visibility(
        &self,
        readers: &[Pubkey],
        kinds: Option<&[u16]>,
        (name, value): (u8, &[u8]),
    ) -> Visibility {
        let group = std::str::from_utf8(value)
            .ok()
            .and_then(|id| Some((id, self.group(id)?)));
        let Some((id, group)) = group else {
            return Visibility::Partial;
        };
        let asks_only_for_states =
            kinds.is_some_and(|kinds| kinds.iter().all(|kind| STATE_KINDS.contains(kind)));
        match name {
            GROUP_TAG => self.visibility_in_group(group, readers, kinds),
            _ if asks_only_for_states && self.can_read_state(readers, id) => Visibility::Full,
            _ => Visibility::Partial,
        }
    }

    fn visibility_in_group(
        &self,
        group: &Group,
        readers: &[Pubkey],
        kinds: Option<&[u16]>,
    ) -> Visibility {
        if self.has_operator_among(readers) {
            return Visibility::Full;
        }
        let asks_for = |kind| kinds.is_none_or(|kinds| kinds.contains(&kind));
        let is_admin = group.has_admin_among(readers);
        if !group.is_for_members_only() || group.has_member_among(readers) {
            let asks_for_admins_events =
                !is_admin && KINDS_NOT_FOR_ALL_MEMBERS.into_iter().any(asks_for);
            return match asks_for_admins_events || asks_for(KIND_DELETE_GROUP) {
                true => Visibility::Partial,
                false => Visibility::Full,
            };
        }
        let may_ask_for_own_event = !readers.is_empty()
            && kinds.is_some_and(|kinds| {
                kinds.contains(&KIND_JOIN_REQUEST) || kinds.contains(&KIND_DELETE_GROUP)
            });
        match group.metadata.is_hidden || may_ask_for_own_event {
            true => Visibility::Partial,
            false => Visibility::Hidden,
        }
    }
}
