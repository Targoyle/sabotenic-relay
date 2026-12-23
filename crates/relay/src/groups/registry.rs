use std::collections::{BTreeMap, BTreeSet};
use std::iter::successors;
use std::sync::Arc;

use sabotenic_proto::{Event, Id, KIND_DELETION, Pubkey, hex};

use super::group::{MembershipChange, Renewal};
use super::invite::{Invite, InviteCode};
use super::{
    Change, Group, GroupId, GroupRefusal, KIND_CREATE_GROUP, KIND_CREATE_INVITE, KIND_DELETE_EVENT,
    KIND_DELETE_GROUP, KIND_EDIT_METADATA, KIND_JOIN_REQUEST, KIND_LEAVE_REQUEST, KIND_PUT_USER,
    KIND_REMOVE_USER, KIND_UPDATE_PINS, MODERATION_KINDS, Metadata, Pin, Roles, STATE_KINDS,
    StaleChange, State, is_management_kind, tags,
};
use crate::config::{Creators, Groups};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub kind: u16,
    pub group: Option<String>,
}

pub trait StoredEvents {
    fn target(&self, id: &Id) -> Option<Target>;
    fn has_id_starting_with(&self, prefix: [u8; 4]) -> bool;
}

#[derive(Debug, Clone, Copy)]
pub struct Circumstances<'a, S> {
    pub now: u64,
    pub author_is_relay_member: bool,
    pub stored: &'a S,
}

#[derive(Debug, Clone)]
pub struct Registry {
    pub(super) settings: Groups,
    pub(super) operators: BTreeSet<Pubkey>,
    pub(super) groups: BTreeMap<GroupId, Arc<Group>>,
    pub(super) being_removed: BTreeMap<GroupId, Option<Arc<Group>>>,
    pub(super) deletions: BTreeMap<GroupId, u64>,
    revision: u64,
}

pub(super) type NextGroups = Vec<(GroupId, Option<Group>)>;

struct Scene<'a> {
    id: &'a GroupId,
    group: &'a Group,
    event: &'a Event,
    now: u64,
}

impl Registry {
    pub fn new(settings: Groups, operators: impl IntoIterator<Item = Pubkey>) -> Self {
        Self {
            settings,
            operators: operators.into_iter().collect(),
            groups: BTreeMap::new(),
            being_removed: BTreeMap::new(),
            deletions: BTreeMap::new(),
            revision: 0,
        }
    }

    pub fn group(&self, id: &str) -> Option<&Group> {
        self.groups.get(id).map(Arc::as_ref)
    }

    pub fn count(&self) -> usize {
        self.groups.len()
    }

    #[cfg(test)]
    pub fn groups(&self) -> impl Iterator<Item = (&GroupId, &Group)> {
        self.groups.iter().map(|(id, group)| (id, group.as_ref()))
    }

    pub fn groups_being_removed(&self) -> impl Iterator<Item = &GroupId> {
        self.being_removed.keys()
    }

    pub fn deleted_at(&self, id: &GroupId) -> Option<u64> {
        self.deletions.get(id).copied()
    }

    pub fn finish_removal(&mut self, id: &str) -> bool {
        self.being_removed.remove(id).is_some()
    }

    pub fn old_deletions(&self, now: u64) -> Vec<GroupId> {
        let max_age = self.settings.max_event_age_secs;
        if max_age == 0 {
            return Vec::new();
        }
        let earliest = now.saturating_sub(max_age);
        let deletions = self.deletions.iter();
        deletions
            .filter(|(id, deleted_at)| {
                **deleted_at < earliest && !self.being_removed.contains_key(*id)
            })
            .map(|(id, _)| id.clone())
            .collect()
    }

    pub fn forget_deletions(&mut self, ids: &[GroupId]) {
        for id in ids {
            self.deletions.remove(id);
        }
    }

    pub fn apply(&mut self, change: Change) -> Result<(), StaleChange> {
        if change.decided_at != self.revision {
            return Err(StaleChange);
        }
        if change.groups.is_empty() {
            return Ok(());
        }
        for (id, group) in change.groups {
            match group {
                Some(group) => {
                    self.deletions.remove(&id);
                    self.groups.insert(id, group);
                }
                None => {
                    self.deletions.insert(id.clone(), change.deleted_at);
                    let removed = self.groups.remove(&id);
                    self.being_removed.insert(id, removed);
                }
            }
        }
        self.revision = self.revision.wrapping_add(1);
        Ok(())
    }

    pub fn decide<S: StoredEvents>(
        &self,
        event: &Event,
        at: &Circumstances<'_, S>,
    ) -> Result<Change, GroupRefusal> {
        if STATE_KINDS.contains(&event.kind) {
            return Err(GroupRefusal::StateEvent);
        }
        let Some(id) = tags::group_id(event, "h")? else {
            return match is_management_kind(event.kind) {
                true => Err(GroupRefusal::MissingTag { tag: "h" }),
                false => Ok(self.nothing()),
            };
        };
        let max_age = self.settings.max_event_age_secs;
        if max_age != 0 && event.created_at < at.now.saturating_sub(max_age) {
            return Err(GroupRefusal::TooOld);
        }
        if MODERATION_KINDS.contains(&event.kind) && tags::has(event, "expiration") {
            return Err(GroupRefusal::Expiring);
        }
        let change = match event.kind {
            KIND_CREATE_GROUP => self.create_group(id, event, at),
            _ => self.decide_in_group(id, event, at),
        }?;
        let references = tags::previous(event)?;
        if !references
            .into_iter()
            .all(|prefix| at.stored.has_id_starting_with(prefix))
        {
            return Err(GroupRefusal::UnknownPrevious);
        }
        Ok(change)
    }

    fn decide_in_group<S: StoredEvents>(
        &self,
        id: &str,
        event: &Event,
        at: &Circumstances<'_, S>,
    ) -> Result<Change, GroupRefusal> {
        let found = self.groups.get_key_value(id);
        let (id, group) = found.ok_or(GroupRefusal::UnknownGroup)?;
        let scene = Scene {
            id,
            group,
            event,
            now: at.now,
        };
        let decided = match event.kind {
            _ if event.created_at < group.founded_at => Err(GroupRefusal::OlderThanGroup),
            KIND_PUT_USER => self.put_user(&scene),
            KIND_REMOVE_USER => self.remove_user(&scene),
            KIND_EDIT_METADATA => self.edit_metadata(&scene),
            KIND_DELETE_EVENT => self.delete_event(&scene, at.stored),
            KIND_DELETE_GROUP => self.delete_group(&scene),
            KIND_CREATE_INVITE => self.create_invite(&scene),
            KIND_UPDATE_PINS => self.update_pins(&scene),
            KIND_JOIN_REQUEST => self.join(&scene),
            KIND_LEAVE_REQUEST => self.leave(&scene),
            kind if MODERATION_KINDS.contains(&kind) => Err(GroupRefusal::UnsupportedModeration),
            _ => self.post(&scene),
        };
        decided.map_err(|refusal| match self.conceals(group, &event.pubkey) {
            true => GroupRefusal::UnknownGroup,
            false => refusal,
        })
    }

    pub(super) fn conceals(&self, group: &Group, pubkey: &Pubkey) -> bool {
        group.metadata.is_hidden && !group.is_member(pubkey) && !self.operators.contains(pubkey)
    }

    fn roles_of_author(&self, scene: &Scene<'_>) -> Roles {
        match self.operators.contains(&scene.event.pubkey) {
            true => Roles::ADMIN,
            false => scene.group.roles_of(&scene.event.pubkey),
        }
    }

    fn require_admin(&self, scene: &Scene<'_>) -> Result<(), GroupRefusal> {
        match self.roles_of_author(scene).is_admin {
            true => Ok(()),
            false => Err(GroupRefusal::NotAllowed),
        }
    }

    fn require_moderator(&self, scene: &Scene<'_>) -> Result<(), GroupRefusal> {
        match self.roles_of_author(scene).can_moderate() {
            true => Ok(()),
            false => Err(GroupRefusal::NotAllowed),
        }
    }

    fn require_room_for_member(&self, group: &Group) -> Result<(), GroupRefusal> {
        require_room(
            "members per group",
            group.members.len(),
            self.settings.max_members,
        )
    }

    fn post(&self, scene: &Scene<'_>) -> Result<Change, GroupRefusal> {
        let Scene { group, event, .. } = scene;
        if group.metadata.is_restricted && !group.is_member(&event.pubkey) {
            return Err(GroupRefusal::MembersOnly);
        }
        if event.kind != KIND_DELETION && !group.metadata.supports(event.kind) {
            return Err(GroupRefusal::UnsupportedKind);
        }
        Ok(self.nothing())
    }

    fn create_group<S>(
        &self,
        id: &str,
        event: &Event,
        at: &Circumstances<'_, S>,
    ) -> Result<Change, GroupRefusal> {
        let is_allowed = match self.settings.creators {
            Creators::Admin => false,
            Creators::Members => at.author_is_relay_member,
            Creators::Anyone => true,
        };
        if !is_allowed && !self.operators.contains(&event.pubkey) {
            return Err(GroupRefusal::CreationNotAllowed);
        }
        let id = GroupId::new(id, self.settings.max_id_bytes)?;
        if self.groups.contains_key(&id) {
            return Err(GroupRefusal::GroupExists);
        }
        if self.being_removed.contains_key(&id) {
            return Err(GroupRefusal::GroupBeingRemoved);
        }
        let earliest = match self.deletions.get(&id) {
            Some(deleted_at) if event.created_at <= *deleted_at => {
                return Err(GroupRefusal::OlderThanDeletion);
            }
            Some(deleted_at) => deleted_at.saturating_add(1),
            None => {
                let count = self.groups.len() + self.deletions.len();
                require_room("groups", count, self.settings.max_groups)?;
                0
            }
        };
        let group = Group::founded_by(
            event.pubkey,
            event.created_at.min(at.now),
            event.created_at.min(at.now).max(earliest),
        );
        let scene = Scene {
            id: &id,
            group: &group,
            event,
            now: at.now,
        };
        Ok(self.change_membership(&scene, group.clone(), event.pubkey))
    }

    fn put_user(&self, scene: &Scene<'_>) -> Result<Change, GroupRefusal> {
        self.require_admin(scene)?;
        let group = scene.group;
        let (pubkey, role_names) = tags::user(scene.event)?;
        let before = group.roles_of(&pubkey);
        let after = Roles::from_names(role_names);
        if !group.is_member(&pubkey) {
            self.require_room_for_member(group)?;
        }
        if before.is_empty() && !after.is_empty() {
            let max = self.settings.max_admins;
            require_room("users with a role per group", group.admins().count(), max)?;
        }
        if before.is_admin && !after.is_admin {
            require_other_admin(group, &pubkey)?;
        }
        let mut next = group.clone();
        next.add_member(pubkey, after, scene.event.created_at.min(scene.now));
        Ok(self.change_membership(scene, next, pubkey))
    }

    fn remove_user(&self, scene: &Scene<'_>) -> Result<Change, GroupRefusal> {
        self.require_moderator(scene)?;
        let (pubkey, _) = tags::user(scene.event)?;
        if !scene.group.roles_of(&pubkey).is_empty() {
            self.require_admin(scene)?;
        }
        self.without_member(scene, pubkey)
    }

    fn leave(&self, scene: &Scene<'_>) -> Result<Change, GroupRefusal> {
        require_slow_changes(scene)?;
        self.without_member(scene, scene.event.pubkey)
    }

    fn without_member(&self, scene: &Scene<'_>, pubkey: Pubkey) -> Result<Change, GroupRefusal> {
        let group = scene.group;
        if !group.is_member(&pubkey) {
            return Err(GroupRefusal::NotAMember);
        }
        if group.roles_of(&pubkey).is_admin {
            require_other_admin(group, &pubkey)?;
        }
        let mut next = group.clone();
        next.remove_member(&pubkey);
        Ok(self.change_membership(scene, next, pubkey))
    }

    pub(super) fn admits(group: &Group, request: &Event) -> Result<bool, GroupRefusal> {
        let code = tags::value(request, "code")?.map(InviteCode::new);
        let is_invited = code.is_some_and(|code| code.is_among(group.invite_codes()));
        Ok(is_invited || !group.metadata.is_closed)
    }

    fn join(&self, scene: &Scene<'_>) -> Result<Change, GroupRefusal> {
        let Scene { group, event, .. } = scene;
        if group.is_member(&event.pubkey) {
            return Err(GroupRefusal::AlreadyMember);
        }
        if !Self::admits(group, event)? {
            return Err(GroupRefusal::Closed);
        }
        require_slow_changes(scene)?;
        self.require_room_for_member(group)?;
        let mut next = Group::clone(group);
        let since = event.created_at.min(scene.now);
        next.add_member(event.pubkey, Roles::default(), since);
        Ok(self.change_membership(scene, next, event.pubkey))
    }

    fn create_invite(&self, scene: &Scene<'_>) -> Result<Change, GroupRefusal> {
        self.require_admin(scene)?;
        let invites = &scene.group.invites;
        let invite = Invite::new(tags::required(scene.event, "code")?, scene.event);
        if invite.code.is_among(scene.group.invite_codes()) {
            return Err(GroupRefusal::InviteExists);
        }
        require_room(
            "invite codes per group",
            invites.len(),
            self.settings.max_invites,
        )?;
        let mut next = scene.group.clone();
        next.invites.insert(scene.event.id, invite);
        Ok(self.change(scene, vec![(scene.id.clone(), Some(next))]))
    }

    fn update_pins(&self, scene: &Scene<'_>) -> Result<Change, GroupRefusal> {
        self.require_moderator(scene)?;
        let Groups {
            max_pins,
            max_address_bytes,
            ..
        } = self.settings;
        let mut next = scene.group.clone();
        next.pins = Pin::list(scene.event, max_pins, max_address_bytes)?;
        Ok(self.change(scene, vec![(scene.id.clone(), Some(next))]))
    }

    fn delete_event(
        &self,
        scene: &Scene<'_>,
        stored: &impl StoredEvents,
    ) -> Result<Change, GroupRefusal> {
        self.require_moderator(scene)?;
        let text = tags::required(scene.event, "e")?;
        let id: Id = hex::decode(text.as_bytes()).ok_or(GroupRefusal::MalformedTag { tag: "e" })?;
        let target_kind = match scene.group.invites.contains_key(&id) {
            true => KIND_CREATE_INVITE,
            false => {
                stored
                    .target(&id)
                    .filter(|target| target.group.as_deref() == Some(scene.id.as_str()))
                    .ok_or(GroupRefusal::UnknownTarget)?
                    .kind
            }
        };
        let next = match target_kind {
            KIND_CREATE_INVITE => {
                self.require_admin(scene)?;
                let mut next = scene.group.clone();
                next.invites.remove(&id);
                vec![(scene.id.clone(), Some(next))]
            }
            KIND_JOIN_REQUEST => Vec::new(),
            kind if is_management_kind(kind) => return Err(GroupRefusal::ModerationTarget),
            _ => Vec::new(),
        };
        let mut change = self.change(scene, next);
        change.to_delete = Some(id);
        let created_at = scene.event.created_at;
        if change.groups.is_empty() && created_at > scene.group.newest_event_at {
            let group = Group {
                newest_event_at: created_at,
                ..scene.group.clone()
            };
            let next = (scene.id.clone(), Some(Arc::new(group)));
            change.groups.push(next);
        }
        Ok(change)
    }

    fn edit_metadata(&self, scene: &Scene<'_>) -> Result<Change, GroupRefusal> {
        self.require_admin(scene)?;
        let Scene {
            id, group, event, ..
        } = scene;
        let mut next = Group::clone(group);
        next.metadata = Metadata::from_event(event, &self.settings)?;
        next.children = reordered_children(group, event)?;
        let parent = tags::group_id(event, "parent")?;
        let parent = parent.map(|id| self.parent_for(scene, id)).transpose()?;
        next.parent = parent.map(|(id, _)| id.clone());
        let has_same_parent = next.parent == group.parent;
        let mut all = vec![(GroupId::clone(id), Some(next))];
        if !has_same_parent {
            all.extend(self.former_parent_of(scene));
            if let Some((parent_id, parent)) = parent {
                let max = self.settings.max_children;
                require_room("children per group", parent.children.len(), max)?;
                let mut parent = parent.clone();
                parent.children.push(GroupId::clone(id));
                all.push((parent_id.clone(), Some(parent)));
            }
        }
        Ok(self.change(scene, all))
    }

    fn delete_group(&self, scene: &Scene<'_>) -> Result<Change, GroupRefusal> {
        self.require_admin(scene)?;
        let orphans = scene.group.children.iter().filter_map(|id| {
            let mut orphan = self.group(id.as_str())?.clone();
            orphan.parent = None;
            Some((id.clone(), Some(orphan)))
        });
        let all = std::iter::once((scene.id.clone(), None))
            .chain(self.former_parent_of(scene))
            .chain(orphans)
            .collect();
        let newest = scene.group.newest_event_at.max(scene.event.created_at);
        Ok(Change {
            deleted_at: newest.max(scene.now),
            ..self.change(scene, all)
        })
    }

    fn former_parent_of(&self, scene: &Scene<'_>) -> Option<(GroupId, Option<Group>)> {
        let id = scene.group.parent.as_ref()?;
        let mut parent = self.group(id.as_str())?.clone();
        parent.children.retain(|child| child != scene.id);
        Some((id.clone(), Some(parent)))
    }

    fn parent_for(&self, scene: &Scene<'_>, id: &str) -> Result<(&GroupId, &Group), GroupRefusal> {
        let author = &scene.event.pubkey;
        if id == scene.id.as_str() {
            return Err(GroupRefusal::Cycle);
        }
        let (id, parent) = self
            .groups
            .get_key_value(id)
            .filter(|(_, parent)| !self.conceals(parent, author))
            .ok_or(GroupRefusal::UnknownParent)?;
        if !parent.roles_of(author).is_admin {
            return Err(GroupRefusal::NotAdminOfParent);
        }
        if self.lineage_of(id).any(|ancestor| ancestor == scene.id) {
            return Err(GroupRefusal::Cycle);
        }
        Ok((id, parent))
    }

    pub(super) fn lineage_of<'a>(&'a self, id: &'a GroupId) -> impl Iterator<Item = &'a GroupId> {
        successors(Some(id), move |id| self.group(id.as_str())?.parent.as_ref())
            .take(self.groups.len())
    }

    pub(super) fn nothing(&self) -> Change {
        Change {
            decided_at: self.revision,
            groups: Vec::new(),
            announcements: Vec::new(),
            states: Vec::new(),
            to_delete: None,
            deleted_at: 0,
        }
    }

    fn change(&self, scene: &Scene<'_>, next: NextGroups) -> Change {
        self.change_with(scene.event, scene.now, next, MembershipChange::None)
    }

    fn change_membership(&self, scene: &Scene<'_>, next: Group, member: Pubkey) -> Change {
        let next = vec![(scene.id.clone(), Some(next))];
        self.change_with(scene.event, scene.now, next, MembershipChange::Of(member))
    }

    pub(super) fn change_with(
        &self,
        cause: &Event,
        now: u64,
        next: NextGroups,
        membership: MembershipChange,
    ) -> Change {
        let mut change = self.nothing();
        for (id, group) in next {
            let before = self.group(id.as_str());
            let group = group.map(|mut group| {
                let Renewal {
                    created_at,
                    announcement,
                    kinds,
                } = group.renew(&id, before, cause, now, membership);
                let group = Arc::new(group);
                change.announcements.extend(announcement);
                change.states.extend(kinds.into_iter().map(|kind| State {
                    created_at,
                    kind,
                    id: id.clone(),
                    group: Arc::clone(&group),
                }));
                group
            });
            change.groups.push((id, group));
        }
        change
    }
}

fn require_room(what: &'static str, count: usize, max: usize) -> Result<(), GroupRefusal> {
    if count >= max {
        return Err(GroupRefusal::TooMany { what, max });
    }
    Ok(())
}

fn require_slow_changes(scene: &Scene<'_>) -> Result<(), GroupRefusal> {
    match scene.group.changes_too_fast(scene.now) {
        true => Err(GroupRefusal::TooFast),
        false => Ok(()),
    }
}

fn require_other_admin(group: &Group, pubkey: &Pubkey) -> Result<(), GroupRefusal> {
    match group.has_other_admin_than(pubkey) {
        true => Ok(()),
        false => Err(GroupRefusal::LastAdmin),
    }
}

fn reordered_children(group: &Group, event: &Event) -> Result<Vec<GroupId>, GroupRefusal> {
    let mut unlisted: BTreeMap<&str, &GroupId> =
        group.children.iter().map(|id| (id.as_str(), id)).collect();
    let listed: Option<Vec<GroupId>> = tags::all(event, "child")
        .map(|values| unlisted.remove(values.first()?.as_str()).cloned())
        .collect();
    listed
        .filter(|_| unlisted.is_empty())
        .ok_or(GroupRefusal::WrongChildren)
}
