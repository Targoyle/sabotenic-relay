use std::sync::Arc;

use sabotenic_proto::Id;

use super::{Group, GroupId};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    pub created_at: u64,
    pub kind: u16,
    pub tags: Vec<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub created_at: u64,
    pub kind: u16,
    pub id: GroupId,
    pub(super) group: Arc<Group>,
}

impl State {
    pub fn tags(&self) -> Vec<Vec<String>> {
        self.group.state_tags(&self.id, self.kind)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the change was decided on an earlier state of the groups")]
pub struct StaleChange;

#[must_use]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub(super) decided_at: u64,
    pub(super) groups: Vec<(GroupId, Option<Arc<Group>>)>,
    pub(super) announcements: Vec<Draft>,
    pub(super) states: Vec<State>,
    pub(super) to_delete: Option<Id>,
    pub(super) deleted_at: u64,
}

impl Change {
    pub fn is_nothing(&self) -> bool {
        self.groups.is_empty() && self.to_delete.is_none()
    }

    pub fn groups(&self) -> impl Iterator<Item = (&GroupId, Option<&Group>)> {
        let groups = self.groups.iter();
        groups.map(|(id, group)| (id, group.as_deref()))
    }

    pub fn announcements(&self) -> &[Draft] {
        &self.announcements
    }

    pub fn states(&self) -> &[State] {
        &self.states
    }

    #[cfg(test)]
    pub fn events_to_publish(&self) -> Vec<Draft> {
        let states = self.states.iter().map(|state| Draft {
            created_at: state.created_at,
            kind: state.kind,
            tags: state.tags(),
        });
        self.announcements.iter().cloned().chain(states).collect()
    }

    pub fn event_to_delete(&self) -> Option<&Id> {
        self.to_delete.as_ref()
    }

    pub fn deleted_group(&self) -> Option<&GroupId> {
        let mut deleted = self.groups.iter().filter(|(_, group)| group.is_none());
        deleted.next().map(|(id, _)| id)
    }
}
