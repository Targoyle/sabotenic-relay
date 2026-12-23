use std::collections::{BTreeMap, BTreeSet};

use sabotenic_proto::{Event, Id, Pubkey, hex};

use crate::config::{Creators, Groups};
use crate::groups::*;

pub const NOW: u64 = 1_700_000_000;
pub const OPERATOR: Pubkey = [0xee; 32];
pub const ALICE: Pubkey = [0xa1; 32];
pub const BOB: Pubkey = [0xb0; 32];
pub const CAROL: Pubkey = [0xca; 32];
pub const DAVE: Pubkey = [0xda; 32];

pub type Tag = Vec<String>;

#[derive(Debug, Default)]
pub struct Stored(pub BTreeMap<Id, (Event, Option<String>)>);

impl StoredEvents for Stored {
    fn target(&self, id: &Id) -> Option<Target> {
        self.0.get(id).map(|(event, group)| Target {
            kind: event.kind,
            group: group.clone(),
        })
    }

    fn has_id_starting_with(&self, prefix: [u8; 4]) -> bool {
        self.0.keys().any(|id| id.starts_with(&prefix))
    }
}

pub struct Simulation {
    pub registry: Registry,
    pub settings: Groups,
    pub stored: Stored,
    pub now: u64,
    pub relay_members: BTreeSet<Pubkey>,
    state_events: BTreeMap<(String, u16), Draft>,
    sent: u64,
}

pub fn tag(values: &[&str]) -> Tag {
    values.iter().map(|value| (*value).to_owned()).collect()
}

pub fn user_tag(pubkey: Pubkey, roles: &[&str]) -> Tag {
    let mut tag = tag(&["p", &hex::encode(&pubkey)]);
    tag.extend(roles.iter().map(|role| (*role).to_owned()));
    tag
}

impl Simulation {
    pub fn new() -> Self {
        Self::with(Groups {
            creators: Creators::Anyone,
            ..Groups::default()
        })
    }

    pub fn with(settings: Groups) -> Self {
        settings.validate().unwrap();
        Self {
            registry: Registry::new(settings.clone(), [OPERATOR]),
            settings,
            stored: Stored::default(),
            now: NOW,
            relay_members: BTreeSet::new(),
            state_events: BTreeMap::new(),
            sent: 0,
        }
    }

    pub fn with_groups(ids: &[&str]) -> Self {
        let mut simulation = Self::new();
        for id in ids {
            simulation.send(ALICE, KIND_CREATE_GROUP, id, &[]).unwrap();
        }
        simulation
    }

    pub fn event(&mut self, author: Pubkey, kind: u16, tags: Vec<Tag>) -> Event {
        self.sent += 1;
        let mut id = [0; 32];
        id[..8].copy_from_slice(&self.sent.wrapping_mul(0x9e37_79b9_7f4a_7c15).to_be_bytes());
        Event {
            id,
            pubkey: author,
            created_at: self.now,
            kind,
            tags,
            content: String::new(),
            sig: [0; 64],
        }
    }

    pub fn send(
        &mut self,
        author: Pubkey,
        kind: u16,
        group: &str,
        tags: &[Tag],
    ) -> Result<Id, GroupRefusal> {
        let tags = std::iter::once(tag(&["h", group]))
            .chain(tags.iter().cloned())
            .collect();
        let event = self.event(author, kind, tags);
        self.submit(event)
    }

    pub fn decide(&self, event: &Event) -> Result<Change, GroupRefusal> {
        self.registry.decide(
            event,
            &Circumstances {
                now: self.now,
                author_is_relay_member: self.relay_members.contains(&event.pubkey),
                stored: &self.stored,
            },
        )
    }

    pub fn submit(&mut self, event: Event) -> Result<Id, GroupRefusal> {
        let change = self.decide(&event)?;
        let id = event.id;
        self.record(event);
        if let Some(target) = change.event_to_delete() {
            self.stored.0.remove(target).expect("保存済みのイベント");
        }
        if let Some(deleted) = change.deleted_group() {
            let deleted = Some(deleted.as_str());
            self.state_events
                .retain(|(id, _), _| Some(id.as_str()) != deleted);
            self.stored
                .0
                .retain(|other, (_, group)| *other == id || group.as_deref() != deleted);
        }
        for draft in change.events_to_publish() {
            if STATE_KINDS.contains(&draft.kind) {
                let address = (draft.tags[0][1].clone(), draft.kind);
                assert_eq!(draft.tags[0][0], "d");
                let replaced = self.state_events.insert(address, draft.clone());
                assert!(replaced.is_none_or(|old| old.created_at < draft.created_at));
            } else {
                let mut event = self.event(OPERATOR, draft.kind, draft.tags.clone());
                event.created_at = draft.created_at;
                self.record(event);
            }
        }
        self.registry.apply(change).unwrap();
        self.check_invariants();
        Ok(id)
    }

    fn record(&mut self, event: Event) {
        let group = event.tag_value("h").map(str::to_owned);
        self.stored.0.insert(event.id, (event, group));
    }

    pub fn group(&self, id: &str) -> &Group {
        self.registry.group(id).expect("グループがある")
    }

    pub fn state_tags(&self, group: &str, kind: u16) -> Option<&[Tag]> {
        let draft = self.state_events.get(&(group.to_owned(), kind))?;
        Some(&draft.tags[1..])
    }

    pub fn state_kinds(&self, group: &str) -> Vec<u16> {
        let addresses = self.state_events.keys();
        let of_group = addresses.filter(|(id, _)| id == group);
        of_group.map(|(_, kind)| *kind).collect()
    }

    pub fn membership_events(&self, group: &str, member: Pubkey) -> Vec<&Event> {
        let member = hex::encode(&member);
        let mut events: Vec<_> = self
            .stored
            .0
            .values()
            .filter(|(event, of)| {
                of.as_deref() == Some(group)
                    && matches!(event.kind, KIND_PUT_USER | KIND_REMOVE_USER)
                    && event.tag_value("p") == Some(&member)
            })
            .map(|(event, _)| event)
            .collect();
        events.sort_by_key(|event| event.created_at);
        events
    }

    fn users_in(&self, group: &str, kind: u16) -> BTreeMap<&str, &[String]> {
        let tags = self.state_tags(group, kind).unwrap_or_default();
        tags.iter()
            .map(|tag| (tag[1].as_str(), &tag[2..]))
            .collect()
    }

    pub fn check_invariants(&self) {
        let Groups {
            max_groups,
            max_members,
            max_admins,
            max_children,
            max_invites,
            max_pins,
            ..
        } = self.settings;
        let count = self.registry.groups().count() + self.registry.groups_being_removed().count();
        assert!(count <= max_groups);
        for (id, group) in self.registry.groups() {
            assert!(group.members().len() <= max_members);
            assert!(group.admins().count() <= max_admins);
            assert!(group.children().len() <= max_children);
            assert!(group.invites.len() <= max_invites);
            assert!(group.pins().len() <= max_pins);
            assert!(group.members().values().any(|roles| roles.is_admin));
            self.check_place_in_tree(id, group);
            self.check_state_events(id, group);
            self.check_membership_events(id, group);
        }
        for (group, _) in self.state_events.keys() {
            assert!(self.registry.group(group).is_some());
        }
    }

    fn check_place_in_tree(&self, id: &GroupId, group: &Group) {
        let distinct: BTreeSet<_> = group.children().iter().collect();
        assert_eq!(distinct.len(), group.children().len());
        for child in group.children() {
            assert_eq!(self.group(child.as_str()).parent(), Some(id));
        }
        let mut seen = BTreeSet::from([id]);
        let mut next = group.parent();
        while let Some(ancestor) = next {
            assert!(seen.insert(ancestor), "循環している: {id}");
            next = self.group(ancestor.as_str()).parent();
        }
        if let Some(parent) = group.parent() {
            assert!(self.group(parent.as_str()).children().contains(id));
        }
    }

    fn check_state_events(&self, id: &GroupId, group: &Group) {
        let mut expected = group.metadata().to_tags();
        expected.extend(group.parent().map(|id| tag(&["parent", id.as_str()])));
        let children = group.children().iter();
        expected.extend(children.map(|id| tag(&["child", id.as_str()])));
        let id = id.as_str();
        assert_eq!(
            self.state_tags(id, KIND_GROUP_METADATA),
            Some(&expected[..])
        );

        let pins: Vec<_> = group.pins().iter().map(Pin::to_tag).collect();
        assert_eq!(
            self.state_tags(id, KIND_GROUP_PINS).unwrap_or_default(),
            pins
        );

        let members = self.users_in(id, KIND_GROUP_MEMBERS);
        let admins = self.users_in(id, KIND_GROUP_ADMINS);
        let expected: Vec<_> = group.members().keys().map(|key| hex::encode(key)).collect();
        assert!(members.keys().eq(expected.iter()));
        assert!(admins.keys().all(|admin| members.contains_key(admin)));
        for (pubkey, roles) in group.members() {
            let names: Vec<_> = roles.names().map(str::to_owned).collect();
            let published = admins.get(hex::encode(pubkey).as_str());
            assert_eq!(published.copied().unwrap_or_default(), names);
        }
        assert_eq!(self.state_tags(id, KIND_GROUP_ROLES).unwrap().len(), 2);
    }

    fn check_membership_events(&self, id: &GroupId, group: &Group) {
        for user in [OPERATOR, ALICE, BOB, CAROL, DAVE] {
            let events = self.membership_events(id.as_str(), user);
            let latest = events.last().map(|event| event.kind);
            let expected = match group.is_member(&user) {
                true => Some(KIND_PUT_USER),
                false => latest.and(Some(KIND_REMOVE_USER)),
            };
            assert_eq!(latest, expected, "{id} {user:?}");
        }
    }
}
