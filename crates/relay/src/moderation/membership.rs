use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Debug, Formatter};
use std::hint::black_box;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::key::Key;
use super::state::{Decision, InvalidState, ListIsFull, Reasons, State, is_one_line};

pub const MAX_ROLES: usize = 64;
pub const MAX_ROLES_PER_MEMBER: usize = 8;
pub const MAX_CLAIMS: usize = 1_000;
pub const MAX_ROLE_ID_BYTES: usize = 64;
pub const MAX_ROLE_LABEL_BYTES: usize = 256;
pub const MAX_ROLE_DESCRIPTION_BYTES: usize = 1024;
pub const MAX_HUE: u16 = 360;
pub const MIN_CLAIM_BYTES: usize = 8;
pub const MAX_CLAIM_BYTES: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum StateChangeError {
    #[error(transparent)]
    ListIsFull(#[from] ListIsFull),
    #[error("there is already a role with this id")]
    RoleExists,
    #[error("there is no role with this id")]
    NoSuchRole,
    #[error("there are already {MAX_ROLES} roles")]
    TooManyRoles,
    #[error("this public key is not a member; add it with allowpubkey first")]
    NotAMember,
    #[error("this member already has {MAX_ROLES_PER_MEMBER} roles")]
    TooManyRolesOfMember,
    #[error("there are already {MAX_CLAIMS} invite codes")]
    TooManyClaims,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Role {
    pub label: Option<String>,
    pub description: Option<String>,
    pub color: Option<u16>,
    pub order: Option<i64>,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Claim(String);

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Membership {
    pub roles: BTreeMap<String, Role>,
    pub assigned: BTreeMap<Key, BTreeSet<String>>,
    pub claims: BTreeSet<Claim>,
}

impl Role {
    pub fn is_valid(&self) -> bool {
        let is_text = |text: &Option<String>, max| {
            text.as_deref()
                .is_none_or(|text| !text.is_empty() && is_one_line(text, max))
        };
        is_text(&self.label, MAX_ROLE_LABEL_BYTES)
            && is_text(&self.description, MAX_ROLE_DESCRIPTION_BYTES)
            && self.color.is_none_or(|hue| hue <= MAX_HUE)
    }
}

impl Claim {
    pub fn new(text: &str) -> Option<Self> {
        let is_accepted = text.len() >= MIN_CLAIM_BYTES && is_one_line(text, MAX_CLAIM_BYTES);
        is_accepted.then(|| Self(text.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        let Self(text) = self;
        text
    }

    fn digest(text: &str) -> [u8; 32] {
        Sha256::digest(text).into()
    }
}

impl Debug for Claim {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("Claim(..)")
    }
}

impl TryFrom<String> for Claim {
    type Error = &'static str;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        Self::new(&text).ok_or("an invite code is too short, too long, or has control characters")
    }
}

impl From<Claim> for String {
    fn from(Claim(text): Claim) -> Self {
        text
    }
}

impl Membership {
    pub fn is_empty(&self) -> bool {
        self.roles.is_empty() && self.assigned.is_empty() && self.claims.is_empty()
    }

    pub fn accepts(&self, offered: &str) -> bool {
        let offered = Claim::digest(offered);
        let matches = self.claims.iter().fold(0, |matches, claim| {
            let differences = Claim::digest(claim.as_str())
                .iter()
                .zip(&offered)
                .fold(0, |differences, (known, offered)| {
                    differences | (known ^ offered)
                });
            matches | u8::from(black_box(differences) == 0)
        });
        black_box(matches) != 0
    }

    pub fn create_role(&mut self, id: String, role: Role) -> Result<(), StateChangeError> {
        if self.roles.contains_key(&id) {
            return Err(StateChangeError::RoleExists);
        }
        if self.roles.len() >= MAX_ROLES {
            return Err(StateChangeError::TooManyRoles);
        }
        self.roles.insert(id, role);
        Ok(())
    }

    pub fn edit_role(&mut self, id: &str, role: Role) -> Result<(), StateChangeError> {
        let current = self.roles.get_mut(id).ok_or(StateChangeError::NoSuchRole)?;
        *current = role;
        Ok(())
    }

    pub fn delete_role(&mut self, id: &str) {
        self.roles.remove(id);
        self.assigned.retain(|_, roles| {
            roles.remove(id);
            !roles.is_empty()
        });
    }

    pub fn unassign_role(&mut self, member: &Key, id: &str) {
        if let Some(roles) = self.assigned.get_mut(member) {
            roles.remove(id);
            if roles.is_empty() {
                self.assigned.remove(member);
            }
        }
    }

    pub fn add_claim(&mut self, claim: Claim) -> Result<(), StateChangeError> {
        if self.claims.len() >= MAX_CLAIMS && !self.claims.contains(&claim) {
            return Err(StateChangeError::TooManyClaims);
        }
        self.claims.insert(claim);
        Ok(())
    }

    pub fn delete_claim(&mut self, claim: &Claim) {
        self.claims.remove(claim);
    }

    pub(super) fn check(&self, members: &Reasons<Key>) -> Result<(), InvalidState> {
        let has_valid_roles = self.roles.len() <= MAX_ROLES
            && self
                .roles
                .iter()
                .all(|(id, role)| is_role_id(id) && role.is_valid());
        if !has_valid_roles {
            return Err(InvalidState::Roles);
        }
        if self.claims.len() > MAX_CLAIMS {
            return Err(InvalidState::Claims);
        }
        let is_wrong = |member: &Key, roles: &BTreeSet<String>| {
            !members.contains_key(member)
                || roles.is_empty()
                || roles.len() > MAX_ROLES_PER_MEMBER
                || roles.iter().any(|id| !self.roles.contains_key(id))
        };
        match self.assigned.iter().find(|(key, ids)| is_wrong(key, ids)) {
            Some((member, _)) => Err(InvalidState::Assignment(*member)),
            None => Ok(()),
        }
    }
}

impl State {
    pub fn has_member(&self, key: &Key) -> bool {
        self.pubkeys.allows(key)
    }

    pub fn members(&self) -> impl Iterator<Item = (&Key, impl Iterator<Item = &String>)> {
        self.pubkeys
            .allowed
            .keys()
            .map(|key| (key, self.membership.assigned.get(key).into_iter().flatten()))
    }

    pub fn decide_pubkey(
        &mut self,
        decision: Decision,
        key: Key,
        reason: String,
    ) -> Result<(), ListIsFull> {
        self.pubkeys.decide(decision, key, reason)?;
        if !self.has_member(&key) {
            self.membership.assigned.remove(&key);
        }
        Ok(())
    }

    pub fn assign_role(&mut self, member: Key, id: String) -> Result<(), StateChangeError> {
        if !self.has_member(&member) {
            return Err(StateChangeError::NotAMember);
        }
        if !self.membership.roles.contains_key(&id) {
            return Err(StateChangeError::NoSuchRole);
        }
        let roles = self.membership.assigned.entry(member).or_default();
        if roles.len() >= MAX_ROLES_PER_MEMBER && !roles.contains(&id) {
            return Err(StateChangeError::TooManyRolesOfMember);
        }
        roles.insert(id);
        Ok(())
    }
}

pub fn is_role_id(id: &str) -> bool {
    !id.is_empty() && is_one_line(id, MAX_ROLE_ID_BYTES)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MEMBER: [u8; 32] = [1; 32];
    const STRANGER: [u8; 32] = [2; 32];

    fn role(label: &str) -> Role {
        Role {
            label: Some(label.to_owned()),
            ..Role::default()
        }
    }

    fn state_with_a_member() -> State {
        let mut state = State::default();
        state
            .decide_pubkey(Decision::Allow, MEMBER.into(), String::new())
            .unwrap();
        state
    }

    fn roles_of(state: &State, member: [u8; 32]) -> Vec<String> {
        let member = Key::from(member);
        state
            .members()
            .filter(|(key, _)| **key == member)
            .flat_map(|(_, roles)| roles.cloned())
            .collect()
    }

    #[test]
    fn 招待コードは完全に一致したときだけ受け付け_削除すると使えなくなる() {
        let mut membership = Membership::default();
        assert!(!membership.accepts(""));
        let codes = ["first-code", "second-code", "招待コード"];
        for code in codes {
            membership.add_claim(Claim::new(code).unwrap()).unwrap();
        }
        for code in codes {
            assert!(membership.accepts(code), "{code}");
        }
        for code in ["", "first-cod", "first-code ", "First-code", "third-code"] {
            assert!(!membership.accepts(code), "{code}");
        }
        membership.delete_claim(&Claim::new("first-code").unwrap());
        assert!(!membership.accepts("first-code"));
        assert!(membership.accepts("second-code"));
    }

    #[test]
    fn 招待コードの長さと文字と件数に上限があり_デバッグ表示に含めない() {
        for text in ["", "1234567", "12345678\n", &"x".repeat(257)] {
            assert_eq!(Claim::new(text), None, "{text:?}");
        }
        for text in ["12345678", &"x".repeat(256)] {
            assert!(Claim::new(text).is_some(), "{text:?}");
        }
        let mut membership = Membership::default();
        let claim = |number: usize| Claim::new(&format!("code-{number:04}")).unwrap();
        for number in 0..MAX_CLAIMS {
            membership.add_claim(claim(number)).unwrap();
        }
        let more = membership.add_claim(claim(MAX_CLAIMS));
        assert_eq!(more, Err(StateChangeError::TooManyClaims));
        membership.add_claim(claim(0)).unwrap();
        assert!(!format!("{membership:?}").contains("code-"));
    }

    #[test]
    fn ロールは_作成と変更を区別し_件数に上限がある() {
        let mut membership = Membership::default();
        let king = "king".to_owned();
        assert_eq!(
            membership.edit_role(&king, role("a")),
            Err(StateChangeError::NoSuchRole)
        );
        membership.create_role(king.clone(), role("a")).unwrap();
        assert_eq!(
            membership.create_role(king.clone(), role("b")),
            Err(StateChangeError::RoleExists)
        );
        assert_eq!(membership.roles[&king], role("a"));
        membership.edit_role(&king, role("b")).unwrap();
        assert_eq!(membership.roles[&king], role("b"));
        for number in 1..MAX_ROLES {
            membership
                .create_role(number.to_string(), Role::default())
                .unwrap();
        }
        assert_eq!(
            membership.create_role("more".to_owned(), Role::default()),
            Err(StateChangeError::TooManyRoles)
        );
    }

    #[test]
    fn ロールはメンバーだけに割り当て_メンバーでなくなるかロールを消すと外れる() {
        let mut state = state_with_a_member();
        let mut assign = |member: [u8; 32], id: &str| state.assign_role(member.into(), id.into());
        assert_eq!(assign(STRANGER, "a"), Err(StateChangeError::NotAMember));
        assert_eq!(assign(MEMBER, "a"), Err(StateChangeError::NoSuchRole));
        for id in ["a", "b"] {
            let created = state.membership.create_role(id.into(), Role::default());
            created.unwrap();
            state.assign_role(MEMBER.into(), id.into()).unwrap();
        }
        assert_eq!(roles_of(&state, MEMBER), ["a", "b"]);
        state.membership.delete_role("a");
        assert_eq!(roles_of(&state, MEMBER), ["b"]);
        state.membership.unassign_role(&MEMBER.into(), "b");
        assert!(state.membership.assigned.is_empty());

        for decision in [Decision::Ban, Decision::Unallow] {
            state
                .decide_pubkey(Decision::Allow, MEMBER.into(), String::new())
                .unwrap();
            state.assign_role(MEMBER.into(), "b".into()).unwrap();
            state
                .decide_pubkey(Decision::Allow, MEMBER.into(), "again".into())
                .unwrap();
            assert_eq!(roles_of(&state, MEMBER), ["b"]);
            state
                .decide_pubkey(decision, MEMBER.into(), String::new())
                .unwrap();
            assert!(!state.has_member(&MEMBER.into()));
            assert!(state.membership.assigned.is_empty(), "{decision:?}");
        }
        state.check().unwrap();
    }

    #[test]
    fn メンバー_1_人のロールの数に上限がある() {
        let mut state = state_with_a_member();
        for number in 0..=MAX_ROLES_PER_MEMBER {
            let id = number.to_string();
            state
                .membership
                .create_role(id.clone(), Role::default())
                .unwrap();
            let assigned = state.assign_role(MEMBER.into(), id);
            let expected = match number {
                MAX_ROLES_PER_MEMBER => Err(StateChangeError::TooManyRolesOfMember),
                _ => Ok(()),
            };
            assert_eq!(assigned, expected);
        }
        state.assign_role(MEMBER.into(), "0".into()).unwrap();
        state.check().unwrap();
    }

    #[test]
    fn 矛盾した内容と上限を超える内容は検証で拒否する() {
        let refusal = |edit: fn(&mut State)| {
            let mut state = state_with_a_member();
            let created = state.membership.create_role("a".into(), Role::default());
            created.unwrap();
            state.check().unwrap();
            edit(&mut state);
            state.check().unwrap_err()
        };
        for edit in [
            (|state| {
                let ids = BTreeSet::from(["a".to_owned()]);
                state.membership.assigned.insert(STRANGER.into(), ids);
            }) as fn(&mut State),
            |state| {
                let ids = BTreeSet::from(["b".to_owned()]);
                state.membership.assigned.insert(MEMBER.into(), ids);
            },
            |state| {
                state
                    .membership
                    .assigned
                    .insert(MEMBER.into(), BTreeSet::new());
            },
        ] {
            let refused = refusal(edit);
            assert!(matches!(refused, InvalidState::Assignment(_)), "{refused}");
        }
        for edit in [
            (|state| {
                state
                    .membership
                    .roles
                    .insert(String::new(), Role::default());
            }) as fn(&mut State),
            |state| {
                let role = Role {
                    color: Some(361),
                    ..Role::default()
                };
                state.membership.roles.insert("b".into(), role);
            },
            |state| {
                state.membership.roles.insert("b".into(), role("a\nb"));
            },
            |state| {
                for number in 0..MAX_ROLES {
                    let id = format!("role-{number}");
                    state.membership.roles.insert(id, Role::default());
                }
            },
        ] {
            assert_eq!(refusal(edit), InvalidState::Roles);
        }
    }
}
