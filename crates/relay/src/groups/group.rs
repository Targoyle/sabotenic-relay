use std::collections::BTreeMap;
use std::sync::Arc;

use sabotenic_proto::{Event, Id, Pubkey, hex};

use super::invite::{Invite, InviteCode};
use super::roles::DESCRIPTIONS;
use super::{
    Draft, GroupId, KIND_GROUP_ADMINS, KIND_GROUP_MEMBERS, KIND_GROUP_METADATA, KIND_GROUP_PINS,
    KIND_GROUP_ROLES, KIND_PUT_USER, KIND_REMOVE_USER, Member, Metadata, Pin, Roles,
};

const MOST_LEAD_OVER_CLOCK_SECS: u64 = 900;
const MOST_LEAD_BY_REQUESTS_SECS: u64 = 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub(super) metadata: Metadata,
    pub(super) parent: Option<GroupId>,
    pub(super) children: Vec<GroupId>,
    pub(super) members: Arc<BTreeMap<Pubkey, Member>>,
    pub(super) invites: BTreeMap<Id, Invite>,
    pub(super) pins: Vec<Pin>,
    pub(super) published_at: u64,
    pub(super) founded_at: u64,
    pub(super) newest_event_at: u64,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum MembershipChange {
    None,
    Of(Pubkey),
    ByVanishing,
}

pub(super) struct Renewal {
    pub created_at: u64,
    pub announcement: Option<Draft>,
    pub kinds: Vec<u16>,
}

#[cfg(test)]
impl Group {
    pub fn metadata(&self) -> &Metadata {
        &self.metadata
    }

    pub fn parent(&self) -> Option<&GroupId> {
        self.parent.as_ref()
    }

    pub fn children(&self) -> &[GroupId] {
        &self.children
    }

    pub fn members(&self) -> &BTreeMap<Pubkey, Member> {
        &self.members
    }

    pub fn pins(&self) -> &[Pin] {
        &self.pins
    }
}

impl Group {
    pub(super) fn founded_by(founder: Pubkey, since: u64, founded_at: u64) -> Self {
        let founder_as_member = Member {
            roles: Roles::ADMIN,
            since,
        };
        Self {
            metadata: Metadata::default(),
            parent: None,
            children: Vec::new(),
            members: Arc::new(BTreeMap::from([(founder, founder_as_member)])),
            invites: BTreeMap::new(),
            pins: Vec::new(),
            published_at: 0,
            founded_at,
            newest_event_at: 0,
        }
    }

    pub fn is_member(&self, pubkey: &Pubkey) -> bool {
        self.members.contains_key(pubkey)
    }

    pub fn roles_of(&self, pubkey: &Pubkey) -> Roles {
        self.members
            .get(pubkey)
            .map_or(Roles::default(), |member| member.roles)
    }

    pub fn admins(&self) -> impl Iterator<Item = (&Pubkey, Roles)> {
        self.members
            .iter()
            .filter(|(_, member)| !member.roles.is_empty())
            .map(|(pubkey, member)| (pubkey, member.roles))
    }

    pub(super) fn add_member(&mut self, pubkey: Pubkey, roles: Roles, since: u64) {
        Arc::make_mut(&mut self.members)
            .entry(pubkey)
            .and_modify(|member| member.roles = roles)
            .or_insert(Member { roles, since });
    }

    pub(super) fn remove_member(&mut self, pubkey: &Pubkey) {
        Arc::make_mut(&mut self.members).remove(pubkey);
    }

    pub(super) fn without_vanished(&self, pubkey: &Pubkey, until: u64) -> Option<Self> {
        let was_member = self
            .members
            .get(pubkey)
            .is_some_and(|member| member.since <= until);
        let is_erased = |invite: &Invite| invite.author == *pubkey && invite.created_at <= until;
        if !was_member && !self.invites.values().any(is_erased) {
            return None;
        }
        let mut next = self.clone();
        next.invites.retain(|_, invite| !is_erased(invite));
        if was_member {
            next.remove_member(pubkey);
        }
        Some(next)
    }

    pub(super) fn invite_codes(&self) -> impl Iterator<Item = &InviteCode> {
        self.invites.values().map(|invite| &invite.code)
    }

    pub(super) fn changes_too_fast(&self, now: u64) -> bool {
        let most_lead = MOST_LEAD_OVER_CLOCK_SECS + MOST_LEAD_BY_REQUESTS_SECS;
        self.published_at > now.saturating_add(most_lead)
    }

    pub(super) fn has_other_admin_than(&self, pubkey: &Pubkey) -> bool {
        self.members
            .iter()
            .any(|(other, member)| member.roles.is_admin && other != pubkey)
    }

    pub(super) fn renew(
        &mut self,
        id: &GroupId,
        before: Option<&Self>,
        cause: &Event,
        now: u64,
        membership: MembershipChange,
    ) -> Renewal {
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
        let announcement = match membership {
            MembershipChange::Of(member) if !is_announced_by_cause => {
                Some(self.membership_event(id, &member, created_at))
            }
            _ => None,
        };
        if !matches!(membership, MembershipChange::ByVanishing) {
            let announced_at = announcement.as_ref().map_or(0, |draft| draft.created_at);
            let newest = cause.created_at.max(announced_at);
            self.newest_event_at = self.newest_event_at.max(newest);
        }
        let renews_members = match membership {
            MembershipChange::None => false,
            MembershipChange::Of(_) => true,
            MembershipChange::ByVanishing => {
                before.is_none_or(|before| before.members != self.members)
            }
        };
        let kinds = self.kinds_to_renew(before, renews_members);
        if announcement.is_some() || !kinds.is_empty() {
            self.published_at = created_at;
        }
        Renewal {
            created_at,
            announcement,
            kinds,
        }
    }

    pub(super) fn all_state_kinds(&self) -> Vec<u16> {
        let mut kinds = self.kinds_to_renew(None, true);
        kinds.push(KIND_GROUP_PINS);
        kinds
    }

    pub(super) fn note_published(&mut self, created_at: u64, now: u64) {
        let most = now.saturating_add(MOST_LEAD_OVER_CLOCK_SECS);
        self.published_at = self.published_at.max(created_at.min(most));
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

    pub(super) fn state_tags(&self, id: &GroupId, kind: u16) -> Vec<Vec<String>> {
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
        tags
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
