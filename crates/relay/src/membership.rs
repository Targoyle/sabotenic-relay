mod announcements;
mod desk;
pub mod quota;

use sabotenic_proto::{Event, Pubkey};
use sabotenic_store::{Store, StoreError};

pub use self::announcements::between as announcements_between;
use self::announcements::{change_of_member, of_everything, published_roles};
pub use self::desk::{Application, Desk, DeskParts};
use crate::moderation::{Decision, Key, State};
use crate::publisher::Draft;
use crate::quota::StorageCost;
use crate::rate::WaitMillis;

const KIND_MEMBER_LIST: u16 = 13534;
const KIND_ROLE: u16 = 33534;
const KIND_MEMBER_ADDED: u16 = 8000;
const KIND_MEMBER_REMOVED: u16 = 8001;
const KIND_JOIN_REQUEST: u16 = 28934;
const KIND_INVITE: u16 = 28935;
const KIND_LEAVE_REQUEST: u16 = 28936;
const CLAIM_TAG: &str = "claim";
const REASON_OF_JOINING: &str = "joined with an invite code";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MembershipRequest {
    Join,
    Leave,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum MalformedRequest {
    #[error(
        "invalid: event creation date is too far off from the current time (at most {max_secs} seconds)"
    )]
    WrongTime { max_secs: u64 },
    #[error("invalid: a request to join must have a `claim` tag with an invite code")]
    NoClaim,
    #[error("invalid: a request to leave must have a `-` tag")]
    NotProtected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MembershipAnswer {
    Joined,
    AlreadyMember,
    WrongClaim,
    Banned,
    Full,
    Left,
    NotAMember,
    TooManyWrongClaims(WaitMillis),
    TooManyJoins(WaitMillis),
    TooManyChanges(WaitMillis),
    NotSaved,
}

impl MembershipRequest {
    pub fn of(event: &Event) -> Option<Self> {
        match event.kind {
            KIND_JOIN_REQUEST => Some(Self::Join),
            KIND_LEAVE_REQUEST => Some(Self::Leave),
            _ => None,
        }
    }

    pub fn check(self, event: &Event, now: u64, max_secs: u64) -> Result<(), MalformedRequest> {
        if event.created_at.abs_diff(now) > max_secs {
            return Err(MalformedRequest::WrongTime { max_secs });
        }
        match self {
            Self::Join if claim_of(event).is_empty() => Err(MalformedRequest::NoClaim),
            Self::Leave if !event.is_protected() => Err(MalformedRequest::NotProtected),
            _ => Ok(()),
        }
    }

    pub fn cost_of_recording(self, request: &Event) -> StorageCost {
        let kind = match self {
            Self::Join => KIND_MEMBER_ADDED,
            Self::Leave => KIND_MEMBER_REMOVED,
        };
        let Draft { tags, content, .. } = change_of_member(kind, &Key::from(request.pubkey));
        let record = Event {
            id: request.id,
            pubkey: request.pubkey,
            created_at: request.created_at,
            kind,
            tags,
            content,
            sig: request.sig,
        };
        let mut json = Vec::new();
        record.write_json(&mut json);
        StorageCost::of(&record, &json)
    }
}

impl MembershipAnswer {
    pub fn has_changed_members(self) -> bool {
        matches!(self, Self::Joined | Self::Left)
    }

    pub fn is_accepted(self) -> bool {
        matches!(
            self,
            Self::Joined | Self::AlreadyMember | Self::Left | Self::NotAMember
        )
    }

    pub fn wait(self) -> Option<WaitMillis> {
        match self {
            Self::TooManyWrongClaims(wait)
            | Self::TooManyJoins(wait)
            | Self::TooManyChanges(wait) => Some(wait),
            _ => None,
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::Joined => "info: welcome to this relay",
            Self::AlreadyMember => "duplicate: you are already a member of this relay",
            Self::WrongClaim => "restricted: that is an invalid invite code",
            Self::Banned => "restricted: this public key is banned from this relay",
            Self::Full => "error: the member list of this relay is full",
            Self::Left => "info: you are no longer a member of this relay",
            Self::NotAMember => "duplicate: you are not a member of this relay",
            Self::TooManyWrongClaims(_) => "rate-limited: too many invalid invite codes",
            Self::TooManyJoins(_) => "rate-limited: too many people joined from your address",
            Self::TooManyChanges(_) => "rate-limited: too many requests to join or leave",
            Self::NotSaved => "error: could not save the change of the member list",
        }
    }
}

pub fn is_published_only_by_the_relay(kind: u16) -> bool {
    matches!(
        kind,
        KIND_MEMBER_LIST | KIND_ROLE | KIND_MEMBER_ADDED | KIND_MEMBER_REMOVED | KIND_INVITE
    )
}

pub fn announcements_at_start(
    relay: &Pubkey,
    state: &State,
    store: &Store,
    now: u64,
) -> Result<Vec<Draft>, StoreError> {
    let published_roles = published_roles(relay, store, now)?;
    Ok(of_everything(relay, state, &published_roles))
}

fn claim_of(event: &Event) -> &str {
    event.tag_value(CLAIM_TAG).unwrap_or_default()
}

fn standing(state: &State, applicant: &Key) -> Result<(), MembershipAnswer> {
    if state.pubkeys.bans(applicant) {
        Err(MembershipAnswer::Banned)
    } else if state.has_member(applicant) {
        Err(MembershipAnswer::AlreadyMember)
    } else {
        Ok(())
    }
}

fn join(state: &mut State, applicant: Key, claim: &str) -> Result<(), MembershipAnswer> {
    standing(state, &applicant)?;
    if !state.membership.accepts(claim) {
        return Err(MembershipAnswer::WrongClaim);
    }
    state
        .decide_pubkey(Decision::Allow, applicant, REASON_OF_JOINING.to_owned())
        .map_err(|_| MembershipAnswer::Full)
}

fn leave(state: &mut State, member: Key) -> Result<(), MembershipAnswer> {
    if !state.has_member(&member) {
        return Err(MembershipAnswer::NotAMember);
    }
    state
        .decide_pubkey(Decision::Unallow, member, String::new())
        .map_err(|_| MembershipAnswer::Full)
}

#[cfg(test)]
mod tests {
    use sabotenic_proto::hex;
    use sabotenic_proto::signing::SigningKey;

    use super::*;
    use crate::moderation::Claim;

    const NOW: u64 = 1_700_000_000;
    const MAX_SECS: u64 = 600;
    const CODE: &str = "invite-code";

    fn event(kind: u16, created_at: u64, tags: &[&[&str]]) -> Event {
        let tags = tags
            .iter()
            .map(|tag| tag.iter().map(|value| (*value).to_owned()).collect())
            .collect();
        SigningKey::from_seed(1).sign_event(created_at, kind, tags, "")
    }

    fn check(event: &Event) -> Result<(), MalformedRequest> {
        MembershipRequest::of(event)
            .unwrap()
            .check(event, NOW, MAX_SECS)
    }

    #[test]
    fn 参加の申請は_時刻と招待コードのタグを確認する() {
        let claim: &[&str] = &["claim", CODE];
        for at in [NOW - MAX_SECS, NOW, NOW + MAX_SECS] {
            assert_eq!(check(&event(28934, at, &[&["-"], claim])), Ok(()));
        }
        let wrong_time = Err(MalformedRequest::WrongTime { max_secs: MAX_SECS });
        for at in [0, NOW - MAX_SECS - 1, NOW + MAX_SECS + 1, u64::MAX >> 1] {
            assert_eq!(check(&event(28934, at, &[claim])), wrong_time, "{at}");
        }
        assert_eq!(check(&event(28934, NOW, &[claim])), Ok(()));
        for tags in [&[][..], &[&["-"][..]], &[&["claim"]], &[&["claim", ""]]] {
            let refused = check(&event(28934, NOW, tags));
            assert_eq!(refused, Err(MalformedRequest::NoClaim), "{tags:?}");
        }
    }

    #[test]
    fn 離脱の申請は_保護のタグが必要になる() {
        assert_eq!(check(&event(28936, NOW, &[&["-"]])), Ok(()));
        assert_eq!(
            check(&event(28936, NOW, &[])),
            Err(MalformedRequest::NotProtected)
        );
        assert_eq!(MembershipRequest::of(&event(28935, NOW, &[])), None);
    }

    #[test]
    fn 申請の前に計上する量は_リレーが発行する増減のイベントと一致する() {
        let member = hex::encode(&SigningKey::from_seed(1).pubkey());
        for (request, recorded) in [(28934, 8000), (28936, 8001)] {
            let request = event(request, NOW, &[&["-"], &["claim", CODE]]);
            let recorded = event(recorded, NOW, &[&["-"], &["p", &member]]);
            let mut json = Vec::new();
            recorded.write_json(&mut json);
            let estimated = MembershipRequest::of(&request)
                .unwrap()
                .cost_of_recording(&request);
            assert_eq!(estimated, StorageCost::of(&recorded, &json));
        }
    }

    #[test]
    fn 正しい招待コードで参加し_もう一度の申請と禁止した相手は参加させない() {
        let mut state = State::default();
        let alice = Key::from([1; 32]);
        let wrong = Err(MembershipAnswer::WrongClaim);
        assert_eq!(join(&mut state, alice, CODE), wrong);
        let claim = Claim::new(CODE).unwrap();
        state.membership.add_claim(claim.clone()).unwrap();
        assert_eq!(join(&mut state, alice, "invite-cod"), wrong);
        assert!(!state.has_member(&alice));
        assert_eq!(join(&mut state, alice, CODE), Ok(()));
        assert!(state.has_member(&alice));
        for code in [CODE, "wrong"] {
            let again = join(&mut state, alice, code);
            assert_eq!(again, Err(MembershipAnswer::AlreadyMember));
        }

        let bob = Key::from([2; 32]);
        state
            .decide_pubkey(Decision::Ban, bob, "spam".to_owned())
            .unwrap();
        assert_eq!(join(&mut state, bob, CODE), Err(MembershipAnswer::Banned));
        assert!(state.pubkeys.bans(&bob));

        assert_eq!(leave(&mut state, alice), Ok(()));
        assert_eq!(leave(&mut state, alice), Err(MembershipAnswer::NotAMember));
        assert_eq!(leave(&mut state, bob), Err(MembershipAnswer::NotAMember));
        assert!(state.pubkeys.bans(&bob));
    }

    #[test]
    fn 応答の接頭辞と可否は仕様の例に合わせる() {
        for (answer, accepted, prefix) in [
            (MembershipAnswer::Joined, true, "info: welcome to "),
            (MembershipAnswer::AlreadyMember, true, "duplicate: "),
            (MembershipAnswer::Left, true, "info: "),
            (MembershipAnswer::NotAMember, true, "duplicate: "),
            (MembershipAnswer::WrongClaim, false, "restricted: "),
            (MembershipAnswer::Banned, false, "restricted: "),
            (
                MembershipAnswer::TooManyWrongClaims(WaitMillis(1)),
                false,
                "rate-limited: ",
            ),
            (
                MembershipAnswer::TooManyJoins(WaitMillis(1)),
                false,
                "rate-limited: ",
            ),
            (MembershipAnswer::NotSaved, false, "error: "),
        ] {
            assert_eq!(answer.is_accepted(), accepted, "{answer:?}");
            let message = answer.message();
            assert!(message.starts_with(prefix), "{message}");
        }
    }
}
