use std::sync::Arc;

use sabotenic_proto::Id;

use super::{Group, GroupId};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    pub created_at: u64,
    pub kind: u16,
    pub tags: Vec<Vec<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the change was decided on an earlier state of the groups")]
pub struct StaleChange;

#[must_use]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub(super) decided_at: u64,
    pub(super) groups: Vec<(GroupId, Option<Arc<Group>>)>,
    pub(super) to_publish: Vec<Draft>,
    pub(super) to_delete: Option<Id>,
}

impl Change {
    pub fn is_nothing(&self) -> bool {
        self.groups.is_empty() && self.to_publish.is_empty() && self.to_delete.is_none()
    }

    pub fn events_to_publish(&self) -> &[Draft] {
        &self.to_publish
    }

    pub fn event_to_delete(&self) -> Option<&Id> {
        self.to_delete.as_ref()
    }

    pub fn deleted_group(&self) -> Option<&GroupId> {
        let mut deleted = self.groups.iter().filter(|(_, group)| group.is_none());
        deleted.next().map(|(id, _)| id)
    }
}
