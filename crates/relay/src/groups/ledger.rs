use std::collections::BTreeMap;
use std::sync::Arc;

use sabotenic_proto::{Id, Pubkey};
use sabotenic_store::{LedgerEntry, LedgerRow};
use serde::{Deserialize, Serialize};

use super::invite::{Invite, InviteCode};
use super::{Change, Group, GroupId, GroupRefusal, Member, Metadata, Pin, Registry, Roles};

pub const GROUP_TAG: u8 = b'h';

const MEMBER: u8 = 1;
const INVITE: u8 = 2;
const PINS: u8 = 3;
const PUBLISHED_AT: u8 = 4;
const BASICS: u8 = 5;
const REMOVED: u8 = 6;

const ADMIN_BIT: u8 = 1;
const MODERATOR_BIT: u8 = 2;

#[derive(Debug, thiserror::Error)]
pub enum LedgerError {
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("a recorded value has an unknown form")]
    Form,
    #[error(transparent)]
    Group(#[from] GroupRefusal),
}

#[derive(Serialize, Deserialize)]
struct Basics {
    id: String,
    metadata: Metadata,
    parent: Option<String>,
    children: Vec<String>,
}

pub fn entries_of(change: &Change, registry: &Registry) -> Vec<LedgerEntry> {
    let mut entries = Vec::new();
    for (id, after) in change.groups() {
        let mut page = Page {
            id,
            entries: &mut entries,
        };
        match after {
            Some(after) => page.note_changes(registry.group(id.as_str()), after),
            None => page.put(vec![REMOVED], id.as_str().as_bytes().to_vec()),
        }
    }
    entries
}

pub fn differences(id: &GroupId, before: &Group, after: &Group) -> Vec<LedgerEntry> {
    let mut entries = Vec::new();
    let mut page = Page {
        id,
        entries: &mut entries,
    };
    page.note_changes(Some(before), after);
    entries
}

struct Page<'a> {
    id: &'a GroupId,
    entries: &'a mut Vec<LedgerEntry>,
}

impl Page<'_> {
    fn put(&mut self, name: Vec<u8>, value: Vec<u8>) {
        self.note(name, Some(value));
    }

    fn note(&mut self, name: Vec<u8>, value: Option<Vec<u8>>) {
        self.entries.push(LedgerEntry {
            topic: (GROUP_TAG, self.id.as_str().as_bytes().to_vec()),
            name,
            value,
        });
    }

    fn put_json(&mut self, name: u8, value: &impl Serialize) {
        match serde_json::to_vec(value) {
            Ok(value) => self.put(vec![name], value),
            Err(error) => tracing::error!(%error, "cannot record the state of a group"),
        }
    }

    fn note_changes(&mut self, before: Option<&Group>, after: &Group) {
        let is_same_members =
            before.is_some_and(|before| Arc::ptr_eq(&before.members, &after.members));
        if !is_same_members {
            let before = before.map(|before| before.members.as_ref());
            self.note_differences(MEMBER, before, &after.members, member_to_bytes);
        }
        let invites = before.map(|before| &before.invites);
        self.note_differences(INVITE, invites, &after.invites, invite_to_bytes);
        if before.map_or(&[][..], |before| &before.pins) != after.pins {
            let pins: Vec<_> = after.pins.iter().map(Pin::to_tag).collect();
            self.put_json(PINS, &pins);
        }
        if before.map(|before| before.published_at) != Some(after.published_at) {
            let published_at = after.published_at.to_be_bytes();
            self.put(vec![PUBLISHED_AT], published_at.to_vec());
        }
        let has_same_basics = before.is_some_and(|before| {
            before.metadata == after.metadata
                && before.parent == after.parent
                && before.children == after.children
        });
        if !has_same_basics {
            let text = |id: &GroupId| id.as_str().to_owned();
            let basics = Basics {
                id: text(self.id),
                metadata: after.metadata.clone(),
                parent: after.parent.as_ref().map(text),
                children: after.children.iter().map(text).collect(),
            };
            self.put_json(BASICS, &basics);
        }
    }

    fn note_differences<V: PartialEq>(
        &mut self,
        kind: u8,
        before: Option<&BTreeMap<[u8; 32], V>>,
        after: &BTreeMap<[u8; 32], V>,
        to_bytes: impl Fn(&V) -> Vec<u8>,
    ) {
        for key in before.into_iter().flat_map(BTreeMap::keys) {
            if !after.contains_key(key) {
                self.note(name_of(kind, key), None);
            }
        }
        for (key, value) in after {
            if before.and_then(|before| before.get(key)) != Some(value) {
                self.put(name_of(kind, key), to_bytes(value));
            }
        }
    }
}

fn name_of(kind: u8, key: &[u8; 32]) -> Vec<u8> {
    let mut name = vec![kind];
    name.extend_from_slice(key);
    name
}

fn member_to_bytes(member: &Member) -> Vec<u8> {
    let Roles {
        is_admin,
        is_moderator,
    } = member.roles;
    let bits = [(is_admin, ADMIN_BIT), (is_moderator, MODERATOR_BIT)];
    let held = bits.into_iter().filter(|(is_held, _)| *is_held);
    let mut bytes = vec![held.fold(0, |all, (_, bit)| all | bit)];
    bytes.extend_from_slice(&member.since.to_be_bytes());
    bytes
}

fn member_from_bytes(bytes: &[u8]) -> Option<Member> {
    let (roles, since) = bytes.split_first()?;
    Some(Member {
        roles: Roles {
            is_admin: roles & ADMIN_BIT != 0,
            is_moderator: roles & MODERATOR_BIT != 0,
        },
        since: time_from_bytes(since)?,
    })
}

fn invite_to_bytes(invite: &Invite) -> Vec<u8> {
    let created_at = invite.created_at.to_be_bytes();
    [invite.code.as_bytes(), &invite.author, &created_at[..]].concat()
}

fn invite_from_bytes(bytes: &[u8]) -> Option<Invite> {
    let (code, rest) = bytes.split_first_chunk::<32>()?;
    let (author, created_at) = rest.split_first_chunk::<32>()?;
    Some(Invite {
        code: InviteCode::from_bytes(*code),
        author: *author,
        created_at: time_from_bytes(created_at)?,
    })
}

fn time_from_bytes(bytes: &[u8]) -> Option<u64> {
    bytes.try_into().ok().map(u64::from_be_bytes)
}

#[derive(Default)]
struct Recorded {
    members: BTreeMap<Pubkey, Member>,
    invites: BTreeMap<Id, Invite>,
    pins: Vec<Pin>,
    published_at: u64,
    basics: Option<Basics>,
    removed: Option<GroupId>,
}

impl Recorded {
    fn read(&mut self, name: &[u8], value: &[u8]) -> Result<(), LedgerError> {
        let (kind, key) = name.split_first().ok_or(LedgerError::Form)?;
        let key = || <[u8; 32]>::try_from(key).map_err(|_| LedgerError::Form);
        match *kind {
            MEMBER => {
                let member = member_from_bytes(value).ok_or(LedgerError::Form)?;
                self.members.insert(key()?, member);
            }
            INVITE => {
                let invite = invite_from_bytes(value).ok_or(LedgerError::Form)?;
                self.invites.insert(key()?, invite);
            }
            PINS => {
                let tags: Vec<Vec<String>> = serde_json::from_slice(value)?;
                self.pins = Pin::from_tags(&tags, usize::MAX, usize::MAX)?;
            }
            PUBLISHED_AT => {
                self.published_at = time_from_bytes(value).ok_or(LedgerError::Form)?;
            }
            BASICS => self.basics = Some(serde_json::from_slice(value)?),
            REMOVED => {
                let id = std::str::from_utf8(value).map_err(|_| LedgerError::Form)?;
                self.removed = Some(GroupId::new(id, usize::MAX)?);
            }
            _ => return Err(LedgerError::Form),
        }
        Ok(())
    }

    fn into_group(self, now: u64) -> Result<Option<(GroupId, Group)>, LedgerError> {
        let Some(basics) = self.basics else {
            return Ok(None);
        };
        let id = |text: String| GroupId::new(&text, usize::MAX);
        let mut group = Group {
            metadata: basics.metadata,
            parent: basics.parent.map(id).transpose()?,
            children: basics
                .children
                .into_iter()
                .map(id)
                .collect::<Result<_, _>>()?,
            members: Arc::new(self.members),
            invites: self.invites,
            pins: self.pins,
            published_at: 0,
        };
        group.note_published(self.published_at, now);
        Ok(Some((id(basics.id)?, group)))
    }
}

pub struct LedgerReader<'r> {
    registry: &'r mut Registry,
    now: u64,
    topic: Vec<u8>,
    recorded: Recorded,
}

impl<'r> LedgerReader<'r> {
    pub fn new(registry: &'r mut Registry, now: u64) -> Self {
        Self {
            registry,
            now,
            topic: Vec::new(),
            recorded: Recorded::default(),
        }
    }

    pub fn read(&mut self, row: LedgerRow<'_>) {
        if self.topic != row.topic {
            self.finish_group();
            self.topic = row.topic.to_vec();
        }
        if let Err(error) = self.recorded.read(row.name, row.value) {
            tracing::error!(%error, "cannot read the recorded state of a group");
        }
    }

    pub fn finish(mut self) {
        self.finish_group();
        self.registry.leave_only_agreed_relations();
    }

    fn finish_group(&mut self) {
        let mut recorded = std::mem::take(&mut self.recorded);
        let removed = recorded.removed.take();
        let group = recorded.into_group(self.now).unwrap_or_else(|error| {
            tracing::error!(%error, "cannot read the recorded state of a group");
            None
        });
        match (removed, group) {
            (Some(id), group) => {
                let group = group.map(|(_, group)| Arc::new(group));
                self.registry.being_removed.insert(id, group);
            }
            (None, Some((id, group))) => {
                self.registry.groups.insert(id, Arc::new(group));
            }
            (None, None) if !self.topic.is_empty() => {
                tracing::error!("the recorded state of a group has no basic information");
            }
            (None, None) => {}
        }
    }
}

impl Registry {
    fn leave_only_agreed_relations(&mut self) {
        let is_child_of = |child: &GroupId, parent: &GroupId| {
            let child = self.group(child.as_str());
            child.is_some_and(|child| child.parent.as_ref() == Some(parent))
        };
        let lists = |parent: &GroupId, child: &GroupId| {
            let parent = self.group(parent.as_str());
            parent.is_some_and(|parent| parent.children.contains(child))
        };
        let mended: Vec<(GroupId, Group)> = self
            .groups
            .iter()
            .filter_map(|(id, group)| {
                let parent = group.parent.clone().filter(|parent| lists(parent, id));
                let children = group.children.iter();
                let children: Vec<_> = children
                    .filter(|child| is_child_of(child, id))
                    .cloned()
                    .collect();
                let is_agreed = parent == group.parent && children == group.children;
                (!is_agreed).then(|| {
                    let mended = Group {
                        parent,
                        children,
                        ..Group::clone(group)
                    };
                    (id.clone(), mended)
                })
            })
            .collect();
        for (id, group) in mended {
            tracing::error!(group = %id, "mended the recorded parent and children of a group");
            self.groups.insert(id, Arc::new(group));
        }
    }
}
