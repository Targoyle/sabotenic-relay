use std::ops::ControlFlow;

use sabotenic_proto::{Event, Filter, KIND_DELETION, Pubkey, hex};
use sabotenic_store::{Store, StoreError};

use super::{KIND_MEMBER_ADDED, KIND_MEMBER_LIST, KIND_MEMBER_REMOVED, KIND_ROLE};
use crate::moderation::{Key, Role, State};
use crate::publisher::{Draft, NO_LIMITS, Subject};

const MEMBER_CHANGES: &[u16] = &[KIND_MEMBER_ADDED, KIND_MEMBER_REMOVED];

pub fn between(relay: &Pubkey, before: &State, after: &State) -> Vec<Draft> {
    let (old, new) = (&before.membership, &after.membership);
    let mut drafts = Vec::new();
    for (id, role) in &new.roles {
        if old.roles.get(id) != Some(role) {
            drafts.push(definition(id, role));
        }
    }
    for id in old.roles.keys().filter(|id| !new.roles.contains_key(*id)) {
        drafts.push(deletion_of_role(relay, id));
    }
    let of_missing = |kind, from: &State, to: &State| {
        let keys = from.pubkeys.allowed.keys();
        keys.filter(|key| !to.has_member(key))
            .map(|key| change_of_member(kind, key))
            .collect::<Vec<_>>()
    };
    let removed = of_missing(KIND_MEMBER_REMOVED, before, after);
    let added = of_missing(KIND_MEMBER_ADDED, after, before);
    if !removed.is_empty() || !added.is_empty() || old.assigned != new.assigned {
        drafts.push(member_list(after));
    }
    drafts.extend(removed);
    drafts.extend(added);
    drafts
}

pub fn of_everything(relay: &Pubkey, state: &State, published_roles: &[String]) -> Vec<Draft> {
    let roles = &state.membership.roles;
    let definitions = roles.iter().map(|(id, role)| definition(id, role));
    let deletions = published_roles
        .iter()
        .filter(|id| !roles.contains_key(*id))
        .map(|id| deletion_of_role(relay, id));
    definitions
        .chain(deletions)
        .chain([member_list(state)])
        .collect()
}

pub fn published_roles(relay: &Pubkey, store: &Store, now: u64) -> Result<Vec<String>, StoreError> {
    let filter = Filter {
        authors: Some(vec![*relay]),
        kinds: Some(vec![KIND_ROLE]),
        ..Filter::default()
    };
    let mut ids = Vec::new();
    store.query_all(vec![filter], now, |record| {
        match Event::from_json(record.json(), &NO_LIMITS) {
            Ok(event) => ids.push(event.d_tag().to_owned()),
            Err(error) => tracing::error!(%error, "cannot read a stored event"),
        }
        ControlFlow::Continue(())
    })?;
    Ok(ids)
}

fn protected(tags: impl IntoIterator<Item = Vec<String>>) -> Vec<Vec<String>> {
    std::iter::once(vec!["-".to_owned()]).chain(tags).collect()
}

fn tag(name: &str, value: impl Into<String>) -> Vec<String> {
    vec![name.to_owned(), value.into()]
}

fn role_subject(id: &str) -> Subject {
    Subject::Address {
        kind: KIND_ROLE,
        identifier: id.to_owned(),
    }
}

fn definition(id: &str, role: &Role) -> Draft {
    let Role {
        label,
        description,
        color,
        order,
    } = role;
    let optional = [
        ("label", label.clone()),
        ("description", description.clone()),
        ("color", color.map(|hue| hue.to_string())),
        ("order", order.map(|order| order.to_string())),
    ];
    let optional = optional
        .into_iter()
        .filter_map(|(name, value)| value.map(|value| tag(name, value)));
    Draft {
        subject: role_subject(id),
        kind: KIND_ROLE,
        tags: protected(std::iter::once(tag("d", id)).chain(optional)),
        content: String::new(),
    }
}

fn deletion_of_role(relay: &Pubkey, id: &str) -> Draft {
    let address = format!("{KIND_ROLE}:{}:{id}", hex::encode(relay));
    Draft {
        subject: role_subject(id),
        kind: KIND_DELETION,
        tags: vec![tag("a", address), tag("k", KIND_ROLE.to_string())],
        content: String::new(),
    }
}

fn member_list(state: &State) -> Draft {
    let members = state.members().map(|(member, roles)| {
        let mut tag = tag("member", member.to_string());
        tag.extend(roles.cloned());
        tag
    });
    Draft {
        subject: Subject::Address {
            kind: KIND_MEMBER_LIST,
            identifier: String::new(),
        },
        kind: KIND_MEMBER_LIST,
        tags: protected(members),
        content: String::new(),
    }
}

pub fn change_of_member(kind: u16, member: &Key) -> Draft {
    Draft {
        subject: Subject::Pubkey {
            kinds: MEMBER_CHANGES,
            pubkey: Pubkey::from(*member),
        },
        kind,
        tags: protected([tag("p", member.to_string())]),
        content: String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::moderation::Decision;

    const RELAY: Pubkey = [9; 32];
    const ALICE: [u8; 32] = [0xaa; 32];
    const BOB: [u8; 32] = [0xbb; 32];

    fn state_with(members: &[[u8; 32]]) -> State {
        let mut state = State::default();
        for member in members {
            state
                .decide_pubkey(Decision::Allow, (*member).into(), "secret reason".into())
                .unwrap();
        }
        state
    }

    fn summary(drafts: &[Draft]) -> Vec<(u16, String)> {
        let as_json = |draft: &Draft| serde_json::to_string(&draft.tags).unwrap();
        let summary = drafts.iter().map(|draft| (draft.kind, as_json(draft)));
        summary.collect()
    }

    fn king() -> Role {
        Role {
            label: Some("king".to_owned()),
            description: Some("ruler of the relay".to_owned()),
            color: Some(37),
            order: Some(-1),
        }
    }

    #[test]
    fn 変わっていなければ何も発行せず_招待コードと理由の変更も発行しない() {
        let before = state_with(&[ALICE]);
        let mut after = before.clone();
        assert!(between(&RELAY, &before, &after).is_empty());
        let claim = crate::moderation::Claim::new("invite-code").unwrap();
        after.membership.add_claim(claim).unwrap();
        after
            .decide_pubkey(Decision::Allow, ALICE.into(), "other".into())
            .unwrap();
        assert!(between(&RELAY, &before, &after).is_empty());
    }

    #[test]
    fn メンバーの増減は_新しい一覧と_それぞれの追加と削除のイベントになる() {
        let (alice, bob) = (hex::encode(&ALICE), hex::encode(&BOB));
        let drafts = between(&RELAY, &state_with(&[ALICE]), &state_with(&[BOB]));
        assert_eq!(
            summary(&drafts),
            [
                (13534, format!(r#"[["-"],["member","{bob}"]]"#)),
                (8001, format!(r#"[["-"],["p","{alice}"]]"#)),
                (8000, format!(r#"[["-"],["p","{bob}"]]"#)),
            ]
        );
        assert_eq!(
            change_of_member(8000, &ALICE.into()).subject,
            drafts[1].subject
        );
        let drafts = between(&RELAY, &state_with(&[ALICE]), &state_with(&[]));
        assert_eq!(summary(&drafts)[0], (13534, r#"[["-"]]"#.to_owned()));
    }

    #[test]
    fn ロールの定義と割り当てを_仕様の形式のタグにする() {
        let before = state_with(&[ALICE, BOB]);
        let mut after = before.clone();
        after.membership.create_role("28b7".into(), king()).unwrap();
        after
            .membership
            .create_role("plain".into(), Role::default())
            .unwrap();
        after.assign_role(BOB.into(), "28b7".into()).unwrap();
        let (alice, bob) = (hex::encode(&ALICE), hex::encode(&BOB));
        let expected = [
            (
                33534,
                r#"[["-"],["d","28b7"],["label","king"],["description","ruler of the relay"],["color","37"],["order","-1"]]"#
                    .to_owned(),
            ),
            (33534, r#"[["-"],["d","plain"]]"#.to_owned()),
            (
                13534,
                format!(r#"[["-"],["member","{alice}"],["member","{bob}","28b7"]]"#),
            ),
        ];
        assert_eq!(summary(&between(&RELAY, &before, &after)), expected);
        assert_eq!(summary(&of_everything(&RELAY, &after, &[])), expected);
    }

    #[test]
    fn ロールを消すと_定義の削除依頼を発行し_割り当てが変われば一覧も発行する() {
        let mut before = state_with(&[ALICE]);
        before.membership.create_role("a".into(), king()).unwrap();
        let mut after = before.clone();
        after.membership.delete_role("a");
        let relay = hex::encode(&RELAY);
        let deletion = (5, format!(r#"[["a","33534:{relay}:a"],["k","33534"]]"#));
        let drafts = between(&RELAY, &before, &after);
        assert_eq!(summary(&drafts), std::slice::from_ref(&deletion));
        assert_eq!(drafts[0].subject, role_subject("a"));

        before.assign_role(ALICE.into(), "a".into()).unwrap();
        let kinds: Vec<u16> = between(&RELAY, &before, &after)
            .iter()
            .map(|draft| draft.kind)
            .collect();
        assert_eq!(kinds, [5, 13534]);
        let drafts = of_everything(&RELAY, &after, &["a".to_owned()]);
        assert_eq!(summary(&drafts)[0], deletion);
    }
}
