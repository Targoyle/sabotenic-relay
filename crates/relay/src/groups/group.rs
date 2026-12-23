use std::collections::BTreeMap;
use std::sync::Arc;

use sabotenic_proto::{Event, Id, Pubkey, hex};

use super::invite::InviteCode;
use super::roles::DESCRIPTIONS;
use super::{
    Draft, GroupId, KIND_GROUP_ADMINS, KIND_GROUP_MEMBERS, KIND_GROUP_METADATA, KIND_GROUP_PINS,
    KIND_GROUP_ROLES, KIND_PUT_USER, KIND_REMOVE_USER, Metadata, Pin, Roles,
};

const MOST_LEAD_OVER_CLOCK_SECS: u64 = 900;
const MOST_LEAD_BY_REQUESTS_SECS: u64 = 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub(super) metadata: Metadata,
    pub(super) parent: Option<GroupId>,
    pub(super) children: Vec<GroupId>,
    pub(super) members: Arc<BTreeMap<Pubkey, Roles>>,
    pub(super) invites: BTreeMap<Id, InviteCode>,
    pub(super) pins: Vec<Pin>,
    pub(super) published_at: u64,
}

impl Group {
    pub(super) fn founded_by(founder: Pubkey) -> Self {
        Self {
            metadata: Metadata::default(),
            parent: None,
            children: Vec::new(),
            members: Arc::new(BTreeMap::from([(founder, Roles::ADMIN)])),
            invites: BTreeMap::new(),
            pins: Vec::new(),
            published_at: 0,
        }
    }

    pub fn metadata(&self) -> &Metadata {
        &self.metadata
    }

    pub fn parent(&self) -> Option<&GroupId> {
        self.parent.as_ref()
    }

    pub fn children(&self) -> &[GroupId] {
        &self.children
    }

    pub fn members(&self) -> &BTreeMap<Pubkey, Roles> {
        &self.members
    }

    pub fn pins(&self) -> &[Pin] {
        &self.pins
    }

    pub fn is_member(&self, pubkey: &Pubkey) -> bool {
        self.members.contains_key(pubkey)
    }

    pub fn roles_of(&self, pubkey: &Pubkey) -> Roles {
        self.members.get(pubkey).copied().unwrap_or_default()
    }

    pub fn admins(&self) -> impl Iterator<Item = (&Pubkey, Roles)> {
        self.members
            .iter()
            .filter(|(_, roles)| !roles.is_empty())
            .map(|(pubkey, roles)| (pubkey, *roles))
    }

    pub(super) fn changes_too_fast(&self, now: u64) -> bool {
        let most_lead = MOST_LEAD_OVER_CLOCK_SECS + MOST_LEAD_BY_REQUESTS_SECS;
        self.published_at > now.saturating_add(most_lead)
    }

    pub(super) fn has_other_admin_than(&self, pubkey: &Pubkey) -> bool {
        self.members
            .iter()
            .any(|(member, roles)| roles.is_admin && member != pubkey)
    }

    pub(super) fn publish(
        &mut self,
        id: &GroupId,
        before: Option<&Self>,
        cause: &Event,
        now: u64,
        changed_member: Option<&Pubkey>,
    ) -> Vec<Draft> {
        let led_by_cause = cause
            .created_at
            .min(now.saturating_add(MOST_LEAD_OVER_CLOCK_SECS));
        let created_at = self
            .published_at
            .saturating_add(1)
            .max(now)
            .max(led_by_cause);
        let is_announced_by_cause = matches!(cause.kind, KIND_PUT_USER | KIND_REMOVE_USER)
            && cause.created_at > self.published_at;
        let announcement = changed_member
            .filter(|_| !is_announced_by_cause)
            .map(|member| self.membership_event(id, member, created_at));
        let snapshots = self
            .kinds_to_renew(before, changed_member.is_some())
            .into_iter()
            .map(|kind| self.snapshot(id, kind, created_at));
        let drafts: Vec<_> = announcement.into_iter().chain(snapshots).collect();
        if !drafts.is_empty() {
            self.published_at = created_at;
        }
        drafts
    }

    fn membership_event(&self, id: &GroupId, member: &Pubkey, created_at: u64) -> Draft {
        let kind = match self.is_member(member) {
            true => KIND_PUT_USER,
            false => KIND_REMOVE_USER,
        };
        let group = tag(["h", id.as_str()]);
        Draft {
            created_at,
            kind,
            tags: vec![group, user_tag(member, self.roles_of(member))],
        }
    }

    fn kinds_to_renew(&self, before: Option<&Self>, renews_members: bool) -> Vec<u16> {
        let Some(before) = before else {
            return vec![
                KIND_GROUP_METADATA,
                KIND_GROUP_ADMINS,
                KIND_GROUP_MEMBERS,
                KIND_GROUP_ROLES,
            ];
        };
        let has_new_metadata = self.metadata != before.metadata
            || self.parent != before.parent
            || self.children != before.children;
        let renewed = [
            (KIND_GROUP_METADATA, has_new_metadata),
            (KIND_GROUP_ADMINS, !self.admins().eq(before.admins())),
            (KIND_GROUP_MEMBERS, renews_members),
            (KIND_GROUP_PINS, self.pins != before.pins),
        ];
        renewed
            .into_iter()
            .filter_map(|(kind, is_renewed)| is_renewed.then_some(kind))
            .collect()
    }

    fn snapshot(&self, id: &GroupId, kind: u16, created_at: u64) -> Draft {
        let mut tags = vec![tag(["d", id.as_str()])];
        match kind {
            KIND_GROUP_METADATA => {
                tags.extend(self.metadata.to_tags());
                tags.extend(self.parent.iter().map(|id| tag(["parent", id.as_str()])));
                tags.extend(self.children.iter().map(|id| tag(["child", id.as_str()])));
            }
            KIND_GROUP_ADMINS => {
                tags.extend(self.admins().map(|(pubkey, roles)| user_tag(pubkey, roles)));
            }
            KIND_GROUP_MEMBERS => {
                let members = self.members.keys();
                tags.extend(members.map(|pubkey| user_tag(pubkey, Roles::default())));
            }
            KIND_GROUP_ROLES => {
                let roles = DESCRIPTIONS.into_iter();
                tags.extend(roles.map(|[name, description]| tag(["role", name, description])));
            }
            KIND_GROUP_PINS => tags.extend(self.pins.iter().map(Pin::to_tag)),
            _ => {}
        }
        Draft {
            created_at,
            kind,
            tags,
        }
    }
}

fn tag<const N: usize>(values: [&str; N]) -> Vec<String> {
    values.map(str::to_owned).to_vec()
}

fn user_tag(pubkey: &Pubkey, roles: Roles) -> Vec<String> {
    let mut tag = vec!["p".to_owned(), hex::encode(pubkey)];
    tag.extend(roles.names().map(str::to_owned));
    tag
}
