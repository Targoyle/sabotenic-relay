use sabotenic_proto::{Id, hex};

use super::simulation::*;
use crate::config::{Creators, Groups};
use crate::groups::*;
use crate::metrics::RefusalReason;

const TECH: &str = "tech";

fn edit(simulation: &mut Simulation, tags: &[Tag]) {
    simulation
        .send(ALICE, KIND_EDIT_METADATA, TECH, tags)
        .unwrap();
}

#[test]
fn グループのタグが無い通常のイベントは対象にしない() {
    let mut simulation = Simulation::new();
    for kind in [0, 1, 5, 7, 8999, 9023, 20001, 30023, 38999, 39006] {
        let event = simulation.event(BOB, kind, vec![tag(&["t", "h"]), tag(&["d", TECH])]);
        assert!(simulation.decide(&event).unwrap().is_nothing(), "{kind}");
    }
}

#[test]
fn 管理と申請のイベントには_グループのタグが要る() {
    let mut simulation = Simulation::with_groups(&[TECH]);
    for kind in (9000..=9022).filter(|kind| is_management_kind(*kind)) {
        let event = simulation.event(ALICE, kind, vec![user_tag(BOB, &[])]);
        let result = simulation.decide(&event);
        assert_eq!(result, Err(GroupRefusal::MissingTag { tag: "h" }), "{kind}");
    }
}

#[test]
fn グループのタグは_値のあるものを_1_つだけ受け付ける() {
    let mut simulation = Simulation::with_groups(&[TECH, "other"]);
    for (tags, refusal) in [
        (vec![tag(&["h"])], GroupRefusal::MissingTag { tag: "h" }),
        (vec![tag(&["h", ""])], GroupRefusal::MissingTag { tag: "h" }),
        (
            vec![tag(&["h", TECH]), tag(&["h", "other"])],
            GroupRefusal::RepeatedTag { tag: "h" },
        ),
    ] {
        let event = simulation.event(ALICE, 9, tags);
        assert_eq!(simulation.decide(&event), Err(refusal));
    }
    let unknown = simulation.send(ALICE, 9, "unknown", &[]);
    assert_eq!(unknown, Err(GroupRefusal::UnknownGroup));
}

#[test]
fn グループの状態のイベントは_誰からも受け付けない() {
    let mut simulation = Simulation::with_groups(&[TECH]);
    for kind in 39000..=39005 {
        for author in [OPERATOR, ALICE, BOB] {
            let event = simulation.event(author, kind, vec![tag(&["d", TECH])]);
            assert_eq!(simulation.decide(&event), Err(GroupRefusal::StateEvent));
        }
    }
}

#[test]
fn 書き込みをメンバーに限ったグループには_メンバーだけが投稿できる() {
    let mut simulation = Simulation::with_groups(&[TECH]);
    simulation.send(BOB, 9, TECH, &[]).unwrap();
    edit(&mut simulation, &[tag(&["restricted"])]);
    for author in [BOB, OPERATOR] {
        let result = simulation.send(author, 9, TECH, &[]);
        assert_eq!(result, Err(GroupRefusal::MembersOnly));
    }
    simulation.send(ALICE, 9, TECH, &[]).unwrap();
    simulation.send(BOB, KIND_JOIN_REQUEST, TECH, &[]).unwrap();
    simulation.send(BOB, 9, TECH, &[]).unwrap();
}

#[test]
fn 対応する_kind_の一覧に無いイベントを拒否し_削除依頼と管理の操作は対象にしない() {
    let mut simulation = Simulation::with_groups(&[TECH]);
    for (kinds, accepts_chat) in [(&["9", "11"][..], true), (&[], false)] {
        let mut supported = tag(&["supported_kinds"]);
        supported.extend(kinds.iter().map(|kind| (*kind).to_owned()));
        edit(&mut simulation, &[supported]);
        assert_eq!(simulation.send(ALICE, 9, TECH, &[]).is_ok(), accepts_chat);
        let result = simulation.send(ALICE, 1, TECH, &[]);
        assert_eq!(result, Err(GroupRefusal::UnsupportedKind));
        simulation.send(ALICE, 5, TECH, &[]).unwrap();
        simulation.send(ALICE, KIND_UPDATE_PINS, TECH, &[]).unwrap();
    }
}

#[test]
fn 作成時刻が古いイベントを拒否し_0_なら拒否しない() {
    for (max_event_age_secs, age, is_accepted) in
        [(3600, 3600, true), (3600, 3601, false), (0, NOW, true)]
    {
        let mut simulation = Simulation::with(Groups {
            creators: Creators::Anyone,
            max_event_age_secs,
            ..Groups::default()
        });
        simulation.now = NOW - age;
        simulation
            .send(ALICE, KIND_CREATE_GROUP, TECH, &[])
            .unwrap();
        simulation.now = NOW;
        for kind in [9, KIND_EDIT_METADATA] {
            let mut event = simulation.event(ALICE, kind, vec![tag(&["h", TECH])]);
            event.created_at -= age;
            let result = simulation.submit(event);
            assert_eq!(result.is_ok(), is_accepted, "{kind} {age}");
            assert!(is_accepted || result == Err(GroupRefusal::TooOld));
        }
    }
}

#[test]
fn グループの作成より前の時刻のイベントは_kind_を問わず拒否する() {
    let mut simulation = Simulation::with_groups(&[TECH]);
    let join = KIND_JOIN_REQUEST;
    for (author, kind) in [(ALICE, 1), (ALICE, 9), (ALICE, 5), (ALICE, 30_000)]
        .into_iter()
        .chain([(ALICE, 20_001), (ALICE, KIND_UPDATE_PINS), (BOB, join)])
    {
        let mut event = simulation.event(author, kind, vec![tag(&["h", TECH])]);
        event.created_at = NOW - 1;
        let refused = simulation.submit(event.clone());
        assert_eq!(refused, Err(GroupRefusal::OlderThanGroup), "{kind}");
        event.created_at = NOW;
        simulation.submit(event).unwrap();
    }
}

#[test]
fn 参照する直前のイベントが_リレーに無ければ拒否する() {
    let mut simulation = Simulation::with_groups(&[TECH]);
    let prefix = |id: &Id| hex::encode(&id[..4]);
    let [first, second] = [(); 2].map(|()| simulation.send(BOB, 9, TECH, &[]).unwrap());
    let known = tag(&["previous", &prefix(&first), &prefix(&second)]);
    simulation.send(BOB, 9, TECH, &[known]).unwrap();
    simulation
        .send(BOB, 9, TECH, &[tag(&["previous"])])
        .unwrap();
    let mut refused = |references: &[&str]| {
        let mut previous = tag(&["previous"]);
        previous.extend(references.iter().map(|text| (*text).to_owned()));
        simulation.send(BOB, 9, TECH, &[previous]).unwrap_err()
    };
    let first = prefix(&first);
    assert_eq!(
        refused(&[&first, "00000000"]),
        GroupRefusal::UnknownPrevious
    );
    for malformed in ["", "0000000", "000000000", "0000000g", "ABCDEF01"] {
        let refusal = GroupRefusal::MalformedTag { tag: "previous" };
        assert_eq!(refused(&[&first, malformed]), refusal, "{malformed:?}");
    }
    let too_many = refused(&[first.as_str(); 51]);
    assert!(matches!(too_many, GroupRefusal::TooMany { max: 50, .. }));
}

#[test]
fn 削除できるのは_同じグループの保存済みのイベントだけで_管理の記録は消せない() {
    let mut simulation = Simulation::with_groups(&[TECH, "other"]);
    let put_moderator = [user_tag(BOB, &["moderator"])];
    let put = simulation
        .send(ALICE, KIND_PUT_USER, TECH, &put_moderator)
        .unwrap();
    let post = simulation.send(CAROL, 9, TECH, &[]).unwrap();
    let elsewhere = simulation.send(CAROL, 9, "other", &[]).unwrap();
    let join = simulation.send(DAVE, KIND_JOIN_REQUEST, TECH, &[]).unwrap();
    let code = [tag(&["code", "pizza"])];
    let invite = simulation
        .send(ALICE, KIND_CREATE_INVITE, TECH, &code)
        .unwrap();
    let mut delete = |author, id: &Id| {
        let target = [tag(&["e", &hex::encode(id)])];
        let result = simulation.send(author, KIND_DELETE_EVENT, TECH, &target);
        if result.is_ok() {
            assert!(!simulation.stored.0.contains_key(id));
        }
        result.map(|_| ())
    };
    assert_eq!(delete(BOB, &elsewhere), Err(GroupRefusal::UnknownTarget));
    assert_eq!(delete(BOB, &[1; 32]), Err(GroupRefusal::UnknownTarget));
    assert_eq!(delete(ALICE, &put), Err(GroupRefusal::ModerationTarget));
    assert_eq!(delete(BOB, &invite), Err(GroupRefusal::NotAllowed));
    delete(BOB, &post).unwrap();
    assert_eq!(delete(BOB, &post), Err(GroupRefusal::UnknownTarget));
    delete(BOB, &join).unwrap();
    assert!(simulation.group(TECH).is_member(&DAVE));
}

#[test]
fn 隠したグループへの拒否は_メンバー以外には存在しないグループと同じ文言で返す() {
    let mut simulation = Simulation::with_groups(&[TECH, "child"]);
    edit(
        &mut simulation,
        &[tag(&["hidden"]), tag(&["closed"]), tag(&["restricted"])],
    );
    let parent = [tag(&["parent", TECH])];
    let attempts = [
        (9, vec![]),
        (KIND_JOIN_REQUEST, vec![tag(&["code", "wrong"])]),
        (KIND_LEAVE_REQUEST, vec![]),
        (KIND_DELETE_GROUP, vec![]),
        (KIND_PUT_USER, vec![user_tag(BOB, &["admin"])]),
        (9011, vec![]),
    ];
    for (kind, tags) in &attempts {
        let result = simulation.send(BOB, *kind, TECH, tags);
        assert_eq!(result, Err(GroupRefusal::UnknownGroup), "{kind}");
    }
    let put_admin = [user_tag(BOB, &["admin"])];
    simulation
        .send(ALICE, KIND_PUT_USER, "child", &put_admin)
        .unwrap();
    let result = simulation.send(BOB, KIND_EDIT_METADATA, "child", &parent);
    assert_eq!(result, Err(GroupRefusal::UnknownParent));

    simulation
        .send(ALICE, KIND_PUT_USER, TECH, &[user_tag(BOB, &[])])
        .unwrap();
    let result = simulation.send(BOB, KIND_DELETE_GROUP, TECH, &[]);
    assert_eq!(result, Err(GroupRefusal::NotAllowed));
    let result = simulation.send(BOB, KIND_EDIT_METADATA, "child", &parent);
    assert_eq!(result, Err(GroupRefusal::NotAdminOfParent));
}

#[test]
fn 拒否の理由文は_決まった接頭辞で始まる() {
    use GroupRefusal::*;
    let tag = "h";
    for (refusals, prefix) in [
        (
            &[
                MissingTag { tag },
                RepeatedTag { tag },
                MalformedTag { tag },
                LongTag { tag, max_bytes: 1 },
                InvalidGroupId { max_bytes: 1 },
                UnknownGroup,
                TooOld,
                OlderThanGroup,
                OlderThanDeletion,
                UnknownPrevious,
                NotAMember,
                UnknownTarget,
                RepeatedPin,
                UnknownParent,
                Cycle,
                WrongChildren,
            ][..],
            "invalid: ",
        ),
        (&[GroupExists, AlreadyMember, InviteExists], "duplicate: "),
        (
            &[
                StateEvent,
                UnsupportedModeration,
                LiveKit,
                TooMany { what: "x", max: 1 },
                UnsupportedKind,
                GroupBeingRemoved,
                ModerationTarget,
            ],
            "blocked: ",
        ),
        (
            &[
                MembersOnly,
                NotAllowed,
                CreationNotAllowed,
                Closed,
                LastAdmin,
                NotAdminOfParent,
            ],
            "restricted: ",
        ),
        (&[TooFast], "rate-limited: "),
    ] {
        for refusal in refusals {
            assert!(refusal.to_string().starts_with(prefix), "{refusal}");
            assert!(RefusalReason::from(*refusal).name().starts_with("group_"));
        }
    }
}
