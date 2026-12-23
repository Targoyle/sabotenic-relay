use sabotenic_store::Visibility;

use super::simulation::*;
use crate::config::{Creators, Groups};
use crate::groups::ledger::GROUP_TAG;
use crate::groups::*;

const TECH: &str = "tech";

fn group_with(roles: &[(sabotenic_proto::Pubkey, &[&str])]) -> Simulation {
    let mut simulation = Simulation::with_groups(&[TECH]);
    for (user, roles) in roles {
        simulation.put(*user, roles).unwrap();
    }
    simulation
}

impl Simulation {
    fn put(
        &mut self,
        user: sabotenic_proto::Pubkey,
        roles: &[&str],
    ) -> Result<sabotenic_proto::Id, GroupRefusal> {
        self.send(ALICE, KIND_PUT_USER, TECH, &[user_tag(user, roles)])
    }

    fn close(&mut self) {
        let closed = [tag(&["closed"])];
        self.send(ALICE, KIND_EDIT_METADATA, TECH, &closed).unwrap();
    }
}

#[test]
fn 作成者は管理者かつメンバーになり_リレーは追加の記録と_4_種類の状態を発行する() {
    let simulation = Simulation::with_groups(&[TECH]);
    let group = simulation.group(TECH);
    assert_eq!(group.metadata(), &Metadata::default());
    assert_eq!(group.roles_of(&ALICE), Roles::ADMIN);
    assert_eq!(group.members().len(), 1);
    assert_eq!(
        simulation.state_kinds(TECH),
        [
            KIND_GROUP_METADATA,
            KIND_GROUP_ADMINS,
            KIND_GROUP_MEMBERS,
            KIND_GROUP_ROLES
        ]
    );
    assert_eq!(
        simulation.state_tags(TECH, KIND_GROUP_METADATA),
        Some(&[][..])
    );
    let admins = simulation.state_tags(TECH, KIND_GROUP_ADMINS);
    assert_eq!(admins, Some(&[user_tag(ALICE, &["admin"])][..]));
    let members = simulation.state_tags(TECH, KIND_GROUP_MEMBERS);
    assert_eq!(members, Some(&[user_tag(ALICE, &[])][..]));
    let roles = simulation.state_tags(TECH, KIND_GROUP_ROLES).unwrap();
    let names: Vec<_> = roles.iter().map(|tag| [&tag[0], &tag[1]]).collect();
    assert_eq!(names, [["role", "admin"], ["role", "moderator"]]);
    let announced = simulation.membership_events(TECH, ALICE);
    assert_eq!(announced.len(), 1);
    assert_eq!(
        announced[0].tags,
        [tag(&["h", TECH]), user_tag(ALICE, &["admin"])]
    );
}

#[test]
fn グループを作成できる人は設定で決まり_リレーの管理者は常に作成できる() {
    for (creators, member, stranger) in [
        (Creators::Admin, false, false),
        (Creators::Members, true, false),
        (Creators::Anyone, true, true),
    ] {
        let mut simulation = Simulation::with(Groups {
            creators,
            ..Groups::default()
        });
        simulation.relay_members.insert(BOB);
        for (author, id, is_allowed) in [
            (OPERATOR, "by-operator", true),
            (BOB, "by-member", member),
            (CAROL, "by-stranger", stranger),
        ] {
            let result = simulation.send(author, KIND_CREATE_GROUP, id, &[]);
            match is_allowed {
                true => assert!(result.is_ok(), "{creators:?} {id}"),
                false => assert_eq!(result, Err(GroupRefusal::CreationNotAllowed)),
            }
        }
    }
}

#[test]
fn 使用中の_id_と_不正な_id_と_上限を超えるグループの作成を拒否する() {
    let mut simulation = Simulation::with(Groups {
        creators: Creators::Anyone,
        max_groups: 2,
        max_id_bytes: 8,
        ..Groups::default()
    });
    let mut create = |id: &str| simulation.send(ALICE, KIND_CREATE_GROUP, id, &[]);
    for id in ["123456789", "あああ", "a\nb", "\u{7f}"] {
        let refusal = GroupRefusal::InvalidGroupId { max_bytes: 8 };
        assert_eq!(create(id), Err(refusal), "{id:?}");
    }
    assert_eq!(create(""), Err(GroupRefusal::MissingTag { tag: "h" }));
    create("12345678").unwrap();
    assert_eq!(create("12345678"), Err(GroupRefusal::GroupExists));
    create("ああ").unwrap();
    let full = GroupRefusal::TooMany {
        what: "groups",
        max: 2,
    };
    assert_eq!(create("third"), Err(full));
}

#[test]
fn 削除したグループの_id_は_イベントの削除が終わるまで再び作成できず_上限にも数える() {
    let mut simulation = Simulation::with(Groups {
        creators: Creators::Anyone,
        max_groups: 1,
        ..Groups::default()
    });
    simulation
        .send(ALICE, KIND_CREATE_GROUP, TECH, &[])
        .unwrap();
    simulation
        .send(ALICE, KIND_DELETE_GROUP, TECH, &[])
        .unwrap();
    assert!(simulation.registry.group(TECH).is_none());
    assert!(simulation.state_kinds(TECH).is_empty());
    let again = simulation.send(BOB, KIND_CREATE_GROUP, TECH, &[]);
    assert_eq!(again, Err(GroupRefusal::GroupBeingRemoved));
    let other = simulation.send(BOB, KIND_CREATE_GROUP, "other", &[]);
    assert!(matches!(other, Err(GroupRefusal::TooMany { .. })));
    let post = simulation.send(ALICE, 9, TECH, &[]);
    assert_eq!(post, Err(GroupRefusal::UnknownGroup));

    assert!(simulation.registry.finish_removal(TECH));
    assert!(!simulation.registry.finish_removal(TECH));
    let other = simulation.send(BOB, KIND_CREATE_GROUP, "other", &[]);
    assert!(matches!(other, Err(GroupRefusal::TooMany { .. })));
    let again = simulation.send(BOB, KIND_CREATE_GROUP, TECH, &[]);
    assert_eq!(again, Err(GroupRefusal::OlderThanDeletion));
    simulation.now += 1;
    simulation.send(BOB, KIND_CREATE_GROUP, TECH, &[]).unwrap();
    assert!(!simulation.group(TECH).is_member(&ALICE));
}

#[test]
fn 削除の記録は_それより古いイベントを時刻だけで拒否できるようになるまで残す() {
    for (max_event_age_secs, forgets) in [(3600, true), (0, false)] {
        let mut simulation = Simulation::with(Groups {
            creators: Creators::Anyone,
            max_event_age_secs,
            ..Groups::default()
        });
        for kind in [KIND_CREATE_GROUP, KIND_DELETE_GROUP] {
            simulation.send(ALICE, kind, TECH, &[]).unwrap();
        }
        let is_old = |simulation: &Simulation, now: u64| {
            let old = simulation.registry.old_deletions(now);
            old.iter().any(|id| id.as_str() == TECH)
        };
        assert!(!is_old(&simulation, NOW + 3601));
        simulation.finish_removal(TECH);
        assert!(!is_old(&simulation, NOW + 3600));
        assert_eq!(is_old(&simulation, NOW + 3601), forgets);
        assert_eq!(is_old(&simulation, u64::MAX), forgets);
    }
}

#[test]
fn 作成した人の時計が進んでいても_ほかの人はすぐに参加できる() {
    let mut simulation = Simulation::new();
    let mut founding = simulation.event(ALICE, KIND_CREATE_GROUP, vec![tag(&["h", TECH])]);
    founding.created_at = NOW + 300;
    simulation.submit(founding).unwrap();
    let mut join = simulation.event(BOB, KIND_JOIN_REQUEST, vec![tag(&["h", TECH])]);
    join.created_at = NOW - 1;
    let refused = simulation.submit(join.clone());
    assert_eq!(refused, Err(GroupRefusal::OlderThanGroup));
    join.created_at = NOW;
    simulation.submit(join).unwrap();
    assert!(simulation.group(TECH).is_member(&BOB));
}

#[test]
fn 管理の操作は_ロールごとに決めたものだけを受け付ける() {
    let moderator_can = [KIND_REMOVE_USER, KIND_DELETE_EVENT, KIND_UPDATE_PINS];
    let kinds = [
        KIND_PUT_USER,
        KIND_REMOVE_USER,
        KIND_EDIT_METADATA,
        KIND_DELETE_EVENT,
        KIND_DELETE_GROUP,
        KIND_CREATE_INVITE,
        KIND_UPDATE_PINS,
    ];
    let new_group = || {
        let mut simulation =
            group_with(&[(BOB, &["moderator"]), (CAROL, &["gardener"]), (DAVE, &[])]);
        let post = simulation.send(DAVE, 9, TECH, &[]).unwrap();
        (simulation, post)
    };
    for kind in kinds {
        for (author, is_allowed) in [
            (OPERATOR, true),
            (ALICE, true),
            (BOB, moderator_can.contains(&kind)),
            (CAROL, false),
            ([7; 32], false),
        ] {
            let (mut simulation, post) = new_group();
            let arguments = match kind {
                KIND_PUT_USER | KIND_REMOVE_USER => vec![user_tag(DAVE, &[])],
                KIND_DELETE_EVENT => vec![tag(&["e", &sabotenic_proto::hex::encode(&post)])],
                KIND_CREATE_INVITE => vec![tag(&["code", "pizza"])],
                _ => vec![],
            };
            let result = simulation.send(author, kind, TECH, &arguments);
            match is_allowed {
                true => assert!(result.is_ok(), "{kind} {result:?}"),
                false => assert_eq!(result, Err(GroupRefusal::NotAllowed), "{kind}"),
            }
        }
    }
}

#[test]
fn 未対応の管理操作は_管理者からでも拒否する() {
    let mut simulation = Simulation::with_groups(&[TECH]);
    for kind in [9003, 9004, 9006, 9011, 9020] {
        let result = simulation.send(ALICE, kind, TECH, &[]);
        assert_eq!(result, Err(GroupRefusal::UnsupportedModeration), "{kind}");
    }
}

#[test]
fn モデレーターは_ロールを持つ利用者を除外できない() {
    let mut simulation = group_with(&[(BOB, &["moderator"]), (CAROL, &["moderator"]), (DAVE, &[])]);
    for target in [ALICE, BOB, CAROL] {
        let result = simulation.send(BOB, KIND_REMOVE_USER, TECH, &[user_tag(target, &[])]);
        assert_eq!(result, Err(GroupRefusal::NotAllowed));
    }
    let remove = [user_tag(DAVE, &[])];
    simulation
        .send(BOB, KIND_REMOVE_USER, TECH, &remove)
        .unwrap();
    let again = simulation.send(BOB, KIND_REMOVE_USER, TECH, &remove);
    assert_eq!(again, Err(GroupRefusal::NotAMember));
}

#[test]
fn 知らないロール名は受け付けるが_権限を与えず_管理者の一覧にも載せない() {
    let mut simulation =
        group_with(&[(BOB, &["ceo", "Admin", ""]), (CAROL, &["moderator", "ceo"])]);
    assert_eq!(simulation.group(TECH).roles_of(&BOB), Roles::default());
    assert!(simulation.group(TECH).is_member(&BOB));
    let admins = [user_tag(ALICE, &["admin"]), user_tag(CAROL, &["moderator"])];
    let published = simulation.state_tags(TECH, KIND_GROUP_ADMINS).unwrap();
    assert_eq!(published, admins);
    let result = simulation.send(BOB, KIND_UPDATE_PINS, TECH, &[]);
    assert_eq!(result, Err(GroupRefusal::NotAllowed));
}

#[test]
fn すでにメンバーの利用者を追加すると_ロールだけを置き換える() {
    let mut simulation = group_with(&[(BOB, &["admin", "moderator"])]);
    let both = Roles {
        is_admin: true,
        is_moderator: true,
    };
    assert_eq!(simulation.group(TECH).roles_of(&BOB), both);
    simulation.put(BOB, &[]).unwrap();
    assert_eq!(simulation.group(TECH).roles_of(&BOB), Roles::default());
    assert_eq!(simulation.group(TECH).members().len(), 2);
}

#[test]
fn 最後の管理者は_降格も除外も退会もできず_別の管理者がいればできる() {
    let demote = |simulation: &mut Simulation| simulation.put(ALICE, &["moderator"]);
    let remove = |simulation: &mut Simulation| {
        simulation.send(ALICE, KIND_REMOVE_USER, TECH, &[user_tag(ALICE, &[])])
    };
    let leave = |simulation: &mut Simulation| simulation.send(ALICE, KIND_LEAVE_REQUEST, TECH, &[]);
    for act in [demote, remove, leave] {
        let mut simulation = group_with(&[(BOB, &["moderator"])]);
        assert_eq!(act(&mut simulation), Err(GroupRefusal::LastAdmin));
        simulation.put(BOB, &["admin"]).unwrap();
        act(&mut simulation).unwrap();
        assert!(!simulation.group(TECH).roles_of(&ALICE).is_admin);
    }
}

#[test]
fn 追加と除外の対象は_正しい公開鍵を_1_つだけ指定する() {
    let mut simulation = Simulation::with_groups(&[TECH]);
    let user = |pubkey| user_tag(pubkey, &[]);
    for kind in [KIND_PUT_USER, KIND_REMOVE_USER] {
        for (tags, refusal) in [
            (vec![], GroupRefusal::MissingTag { tag: "p" }),
            (vec![tag(&["p"])], GroupRefusal::MissingTag { tag: "p" }),
            (
                vec![tag(&["p", "b0"])],
                GroupRefusal::MalformedTag { tag: "p" },
            ),
            (
                vec![user(BOB), user(CAROL)],
                GroupRefusal::RepeatedTag { tag: "p" },
            ),
        ] {
            let result = simulation.send(ALICE, kind, TECH, &tags);
            assert_eq!(result, Err(refusal), "{kind} {tags:?}");
        }
    }
}

#[test]
fn メンバーと管理者の数に上限がある() {
    let mut simulation = Simulation::with(Groups {
        creators: Creators::Anyone,
        max_members: 3,
        max_admins: 2,
        ..Groups::default()
    });
    simulation
        .send(ALICE, KIND_CREATE_GROUP, TECH, &[])
        .unwrap();
    simulation.put(BOB, &["moderator"]).unwrap();
    let too_many_admins = GroupRefusal::TooMany {
        what: "users with a role per group",
        max: 2,
    };
    assert_eq!(simulation.put(CAROL, &["admin"]), Err(too_many_admins));
    simulation.put(CAROL, &[]).unwrap();
    let full = GroupRefusal::TooMany {
        what: "members per group",
        max: 3,
    };
    assert_eq!(simulation.put(DAVE, &[]), Err(full));
    let join = simulation.send(DAVE, KIND_JOIN_REQUEST, TECH, &[]);
    assert_eq!(join, Err(full));
    simulation.put(BOB, &["admin"]).unwrap();
}

#[test]
fn 開いているグループへの参加申請は受け付け_メンバーからの申請は_duplicate_で拒否する() {
    let mut simulation = Simulation::with_groups(&[TECH]);
    simulation.send(BOB, KIND_JOIN_REQUEST, TECH, &[]).unwrap();
    assert_eq!(simulation.group(TECH).roles_of(&BOB), Roles::default());
    let announced = simulation.membership_events(TECH, BOB);
    assert_eq!(announced.len(), 1);
    assert_eq!(announced[0].kind, KIND_PUT_USER);
    let again = simulation.send(BOB, KIND_JOIN_REQUEST, TECH, &[]);
    assert_eq!(again, Err(GroupRefusal::AlreadyMember));
    assert!(again.unwrap_err().to_string().starts_with("duplicate: "));
}

#[test]
fn 閉じたグループには_有効な招待コードがあるときだけ参加できる() {
    let mut simulation = Simulation::with_groups(&[TECH]);
    simulation.close();
    let code = |code: &str| [tag(&["code", code])];
    let join = |simulation: &mut Simulation, user, tags: &[Tag]| {
        simulation.send(user, KIND_JOIN_REQUEST, TECH, tags)
    };
    for tags in [&[][..], &code("pizza"), &code(""), &[tag(&["code"])]] {
        assert_eq!(join(&mut simulation, BOB, tags), Err(GroupRefusal::Closed));
    }
    let invite = simulation
        .send(ALICE, KIND_CREATE_INVITE, TECH, &code("pizza"))
        .unwrap();
    assert_eq!(
        join(&mut simulation, BOB, &code("pizz")),
        Err(GroupRefusal::Closed)
    );
    join(&mut simulation, BOB, &code("pizza")).unwrap();
    join(&mut simulation, CAROL, &code("pizza")).unwrap();

    let revoke = [tag(&["e", &sabotenic_proto::hex::encode(&invite)])];
    simulation
        .send(ALICE, KIND_DELETE_EVENT, TECH, &revoke)
        .unwrap();
    assert_eq!(
        join(&mut simulation, DAVE, &code("pizza")),
        Err(GroupRefusal::Closed)
    );
}

#[test]
fn 招待コードは_空と重複と上限超過を拒否する() {
    let mut simulation = Simulation::with(Groups {
        creators: Creators::Anyone,
        max_invites: 2,
        ..Groups::default()
    });
    simulation
        .send(ALICE, KIND_CREATE_GROUP, TECH, &[])
        .unwrap();
    let mut invite = |codes: &[Tag]| simulation.send(ALICE, KIND_CREATE_INVITE, TECH, codes);
    let missing = GroupRefusal::MissingTag { tag: "code" };
    assert_eq!(invite(&[]), Err(missing));
    assert_eq!(invite(&[tag(&["code", ""])]), Err(missing));
    let two = [tag(&["code", "a"]), tag(&["code", "b"])];
    assert_eq!(invite(&two), Err(GroupRefusal::RepeatedTag { tag: "code" }));
    invite(&two[..1]).unwrap();
    assert_eq!(invite(&two[..1]), Err(GroupRefusal::InviteExists));
    invite(&two[1..]).unwrap();
    let result = invite(&[tag(&["code", "c"])]);
    assert!(matches!(result, Err(GroupRefusal::TooMany { max: 2, .. })));
}

#[test]
fn 退会すると_リレーが除外の記録を発行し_メンバーでなければ拒否する() {
    let mut simulation = group_with(&[(BOB, &["moderator"])]);
    simulation.send(BOB, KIND_LEAVE_REQUEST, TECH, &[]).unwrap();
    assert!(!simulation.group(TECH).is_member(&BOB));
    let last = *simulation.membership_events(TECH, BOB).last().unwrap();
    assert_eq!(last.kind, KIND_REMOVE_USER);
    assert_eq!(last.tags, [tag(&["h", TECH]), user_tag(BOB, &[])]);
    let again = simulation.send(BOB, KIND_LEAVE_REQUEST, TECH, &[]);
    assert_eq!(again, Err(GroupRefusal::NotAMember));
}

#[test]
fn 時計の遅れた管理者の操作でも_作成時刻が最も新しい記録は今の状態を示す() {
    let mut simulation = Simulation::with_groups(&[TECH]);
    simulation.now += 600;
    simulation.send(BOB, KIND_JOIN_REQUEST, TECH, &[]).unwrap();
    let tags = vec![tag(&["h", TECH]), user_tag(BOB, &[])];
    let mut late = simulation.event(ALICE, KIND_REMOVE_USER, tags.clone());
    late.created_at -= 300;
    simulation.submit(late).unwrap();
    assert_eq!(simulation.membership_events(TECH, BOB).len(), 3);

    let mut early = simulation.event(ALICE, KIND_PUT_USER, tags);
    early.created_at += 600;
    simulation.submit(early).unwrap();
    assert_eq!(simulation.membership_events(TECH, BOB).len(), 4);
    simulation.send(BOB, KIND_LEAVE_REQUEST, TECH, &[]).unwrap();
    let last = *simulation.membership_events(TECH, BOB).last().unwrap();
    assert_eq!(last.kind, KIND_REMOVE_USER);
    assert_eq!(last.created_at, simulation.now + 601);
}

#[test]
fn 参加と退会を繰り返して発行時刻が進みすぎると_申請だけを拒否し_管理者の操作は受け付ける() {
    let mut simulation = Simulation::with_groups(&[TECH]);
    let refusal = (0..2000)
        .map(|at| [KIND_JOIN_REQUEST, KIND_LEAVE_REQUEST][at % 2])
        .find_map(|kind| simulation.send(BOB, kind, TECH, &[]).err());
    assert_eq!(refusal, Some(GroupRefusal::TooFast));
    let latest = simulation
        .membership_events(TECH, BOB)
        .last()
        .unwrap()
        .created_at;
    assert_eq!(latest, simulation.now + 961);
    let add = [user_tag(CAROL, &[])];
    simulation.send(ALICE, KIND_PUT_USER, TECH, &add).unwrap();
    let still = simulation.send(DAVE, KIND_JOIN_REQUEST, TECH, &[]);
    assert_eq!(still, Err(GroupRefusal::TooFast));
    simulation.now += 10;
    simulation.send(DAVE, KIND_JOIN_REQUEST, TECH, &[]).unwrap();
}

#[test]
fn 作り直したグループの_以前の削除の記録は_送った人とリレーの管理者だけが読める() {
    let mut simulation = Simulation::with_groups(&[TECH]);
    for flags in [&[][..], &[tag(&["private"])], &[tag(&["hidden"])]] {
        simulation
            .send(ALICE, KIND_EDIT_METADATA, TECH, flags)
            .unwrap();
        let registry = &simulation.registry;
        let group = (GROUP_TAG, TECH.as_bytes());
        for (reader, reads) in [
            (ALICE, false),
            (BOB, true),
            (CAROL, false),
            (OPERATOR, true),
        ] {
            let can_read = registry.can_read_tag(&[reader], KIND_DELETE_GROUP, &BOB, group);
            assert_eq!(can_read, reads, "{flags:?}");
            for kinds in [None, Some(&[1, KIND_DELETE_GROUP][..])] {
                let visibility = registry.visibility(&[reader], kinds, group);
                let is_full = visibility == Visibility::Full;
                assert_eq!(is_full, reader == OPERATOR, "{flags:?} {kinds:?}");
            }
        }
        let asks = Some(&[KIND_DELETE_GROUP][..]);
        assert_eq!(
            registry.visibility(&[BOB], asks, group),
            Visibility::Partial
        );
        assert!(!registry.can_read_tag(&[], KIND_DELETE_GROUP, &BOB, group));
        assert_ne!(registry.visibility(&[], asks, group), Visibility::Full);
        assert_eq!(
            registry.visibility(&[ALICE], Some(&[1, 9009]), group),
            Visibility::Full
        );
    }
}

#[test]
fn 以前の状態に対して決めた変更は適用しない() {
    let mut simulation = Simulation::with_groups(&[TECH]);
    let join = |simulation: &mut Simulation, user| {
        let event = simulation.event(user, KIND_JOIN_REQUEST, vec![tag(&["h", TECH])]);
        simulation.decide(&event).unwrap()
    };
    let [first, second] = [BOB, CAROL].map(|user| join(&mut simulation, user));
    simulation.registry.apply(first).unwrap();
    assert_eq!(simulation.registry.apply(second), Err(StaleChange));
    assert!(simulation.group(TECH).is_member(&BOB));
    assert!(!simulation.group(TECH).is_member(&CAROL));
}
