use super::simulation::*;
use crate::config::{Creators, Groups};
use crate::groups::*;

fn metadata(name: &str, parent: Option<&str>, children: &[&str]) -> Vec<Tag> {
    let mut tags = vec![tag(&["name", name])];
    tags.extend(parent.map(|id| tag(&["parent", id])));
    tags.extend(children.iter().map(|id| tag(&["child", id])));
    tags
}

fn edit(
    simulation: &mut Simulation,
    id: &str,
    parent: Option<&str>,
    children: &[&str],
) -> Result<(), GroupRefusal> {
    let tags = metadata(id, parent, children);
    let result = simulation.send(ALICE, KIND_EDIT_METADATA, id, &tags);
    result.map(|_| ())
}

fn published<'a>(simulation: &'a Simulation, id: &str) -> &'a [Tag] {
    simulation.state_tags(id, KIND_GROUP_METADATA).unwrap()
}

fn chain(ids: &[&str]) -> Simulation {
    let mut simulation = Simulation::with_groups(ids);
    for pair in ids.windows(2) {
        edit(&mut simulation, pair[1], Some(pair[0]), &[]).unwrap();
    }
    simulation
}

#[test]
fn 親を設定すると_子の_parent_と親の_child_の両方を更新する() {
    let mut simulation = Simulation::with_groups(&["tech", "nostr"]);
    edit(&mut simulation, "nostr", Some("tech"), &[]).unwrap();
    assert_eq!(
        published(&simulation, "nostr"),
        metadata("nostr", Some("tech"), &[])
    );
    assert_eq!(published(&simulation, "tech"), [tag(&["child", "nostr"])]);
}

#[test]
fn 親のタグが無い編集は_子を根に戻し_親の_child_からも除く() {
    let mut simulation = chain(&["tech", "nostr"]);
    edit(&mut simulation, "nostr", None, &[]).unwrap();
    assert_eq!(
        published(&simulation, "nostr"),
        metadata("nostr", None, &[])
    );
    assert!(published(&simulation, "tech").is_empty());
}

#[test]
fn 親を変えると_新しい親と以前の親の両方を更新する() {
    let mut simulation = chain(&["tech", "nostr"]);
    simulation
        .send(ALICE, KIND_CREATE_GROUP, "social", &[])
        .unwrap();
    edit(&mut simulation, "nostr", Some("social"), &[]).unwrap();
    assert_eq!(
        published(&simulation, "nostr"),
        metadata("nostr", Some("social"), &[])
    );
    assert_eq!(published(&simulation, "social"), [tag(&["child", "nostr"])]);
    assert!(published(&simulation, "tech").is_empty());
}

#[test]
fn 親のタグが_2_つ以上ある編集と_値の無い親のタグを拒否する() {
    let mut simulation = Simulation::with_groups(&["tech", "social", "nostr"]);
    let two = [tag(&["parent", "tech"]), tag(&["parent", "social"])];
    let result = simulation.send(ALICE, KIND_EDIT_METADATA, "nostr", &two);
    assert_eq!(result, Err(GroupRefusal::RepeatedTag { tag: "parent" }));
    for empty in [tag(&["parent"]), tag(&["parent", ""])] {
        let result = simulation.send(ALICE, KIND_EDIT_METADATA, "nostr", &[empty]);
        assert_eq!(result, Err(GroupRefusal::MissingTag { tag: "parent" }));
    }
}

#[test]
fn 自分自身を親にする編集を拒否する() {
    let mut simulation = Simulation::with_groups(&["tech"]);
    let result = edit(&mut simulation, "tech", Some("tech"), &[]);
    assert_eq!(result, Err(GroupRefusal::Cycle));
}

#[test]
fn 子孫を親にして循環する編集を拒否する() {
    let mut simulation = chain(&["a", "b", "c", "d"]);
    for descendant in ["b", "c", "d"] {
        let result = edit(&mut simulation, "a", Some(descendant), &["b"]);
        assert_eq!(result, Err(GroupRefusal::Cycle), "{descendant}");
    }
    edit(&mut simulation, "d", Some("a"), &[]).unwrap();
}

#[test]
fn 存在しない親を拒否する() {
    let mut simulation = Simulation::with_groups(&["nostr"]);
    let result = edit(&mut simulation, "nostr", Some("tech"), &[]);
    assert_eq!(result, Err(GroupRefusal::UnknownParent));
}

#[test]
fn 親の管理者でもある人だけが_その親を指定して編集できる() {
    let mut simulation = chain(&["tech", "nostr"]);
    let put = |simulation: &mut Simulation, group: &str, roles: &[&str]| {
        let user = [user_tag(BOB, roles)];
        simulation.send(ALICE, KIND_PUT_USER, group, &user).unwrap();
    };
    put(&mut simulation, "nostr", &["admin"]);
    let same_parent = metadata("renamed", Some("tech"), &[]);
    for roles in [&[][..], &["moderator"]] {
        put(&mut simulation, "tech", roles);
        let result = simulation.send(BOB, KIND_EDIT_METADATA, "nostr", &same_parent);
        assert_eq!(result, Err(GroupRefusal::NotAdminOfParent), "{roles:?}");
    }
    let by_operator = simulation.send(OPERATOR, KIND_EDIT_METADATA, "nostr", &same_parent);
    assert_eq!(by_operator, Err(GroupRefusal::NotAdminOfParent));
    put(&mut simulation, "tech", &["admin"]);
    simulation
        .send(BOB, KIND_EDIT_METADATA, "nostr", &same_parent)
        .unwrap();
    assert_eq!(published(&simulation, "nostr"), same_parent);
}

#[test]
fn 親の管理者でなくても_子の管理者は親から外せる() {
    let mut simulation = chain(&["tech", "nostr"]);
    let put = [user_tag(BOB, &["admin"])];
    simulation
        .send(ALICE, KIND_PUT_USER, "nostr", &put)
        .unwrap();
    simulation
        .send(BOB, KIND_EDIT_METADATA, "nostr", &[])
        .unwrap();
    assert!(published(&simulation, "tech").is_empty());
}

#[test]
fn 新しい子は_child_の末尾に加わる() {
    let mut simulation = Simulation::with_groups(&["tech", "c", "a", "b"]);
    for id in ["c", "a", "b"] {
        edit(&mut simulation, id, Some("tech"), &[]).unwrap();
    }
    let children = ["c", "a", "b"].map(|id| tag(&["child", id]));
    assert_eq!(published(&simulation, "tech"), children);
}

#[test]
fn 子を全部含まない編集と_子でないものや重複を含む編集を拒否する() {
    let mut simulation = Simulation::with_groups(&["tech", "a", "b", "other"]);
    for id in ["a", "b"] {
        edit(&mut simulation, id, Some("tech"), &[]).unwrap();
    }
    for children in [
        &[][..],
        &["a"],
        &["b"],
        &["a", "a"],
        &["a", "b", "b"],
        &["a", "b", "other"],
        &["a", "b", "unknown"],
    ] {
        let result = edit(&mut simulation, "tech", None, children);
        assert_eq!(result, Err(GroupRefusal::WrongChildren), "{children:?}");
    }
    let without_value = [tag(&["child", "a"]), tag(&["child", "b"]), tag(&["child"])];
    let result = simulation.send(ALICE, KIND_EDIT_METADATA, "tech", &without_value);
    assert_eq!(result, Err(GroupRefusal::WrongChildren));
}

#[test]
fn 子を全部含む編集で_子の順序を入れ替えられる() {
    let mut simulation = Simulation::with_groups(&["tech", "a", "b", "c"]);
    for id in ["a", "b", "c"] {
        edit(&mut simulation, id, Some("tech"), &[]).unwrap();
    }
    edit(&mut simulation, "tech", None, &["c", "a", "b"]).unwrap();
    assert_eq!(
        published(&simulation, "tech"),
        metadata("tech", None, &["c", "a", "b"])
    );
}

#[test]
fn 親を削除すると_残った子は根になる() {
    let mut simulation = chain(&["root", "tech", "nostr", "nip29"]);
    simulation.send(ALICE, KIND_CREATE_GROUP, "b", &[]).unwrap();
    edit(&mut simulation, "b", Some("tech"), &[]).unwrap();
    simulation
        .send(ALICE, KIND_DELETE_GROUP, "tech", &[])
        .unwrap();
    assert!(
        published(&simulation, "root")
            .iter()
            .all(|tag| tag[0] != "child")
    );
    assert_eq!(
        published(&simulation, "nostr"),
        metadata("nostr", None, &["nip29"])
    );
    assert_eq!(published(&simulation, "b"), metadata("b", None, &[]));
    assert_eq!(
        published(&simulation, "nip29"),
        metadata("nip29", Some("nostr"), &[])
    );
}

#[test]
fn 子の数に上限があり_すでに子であれば上限に達していても編集できる() {
    let mut simulation = Simulation::with(Groups {
        creators: Creators::Anyone,
        max_children: 1,
        ..Groups::default()
    });
    for id in ["tech", "a", "b"] {
        simulation.send(ALICE, KIND_CREATE_GROUP, id, &[]).unwrap();
    }
    edit(&mut simulation, "a", Some("tech"), &[]).unwrap();
    let result = edit(&mut simulation, "b", Some("tech"), &[]);
    let refusal = GroupRefusal::TooMany {
        what: "children per group",
        max: 1,
    };
    assert_eq!(result, Err(refusal));
    edit(&mut simulation, "a", Some("tech"), &[]).unwrap();
}

#[test]
fn メンバーとロールは_親子の間で引き継がない() {
    let mut simulation = chain(&["tech", "nostr"]);
    let restricted = metadata("nostr", Some("tech"), &[])
        .into_iter()
        .chain([tag(&["restricted"])])
        .collect::<Vec<_>>();
    simulation
        .send(ALICE, KIND_EDIT_METADATA, "nostr", &restricted)
        .unwrap();
    let put = [user_tag(BOB, &["admin"])];
    simulation.send(ALICE, KIND_PUT_USER, "tech", &put).unwrap();
    assert!(!simulation.group("nostr").is_member(&BOB));
    let post = simulation.send(BOB, 9, "nostr", &[]);
    assert_eq!(post, Err(GroupRefusal::MembersOnly));
    let manage = simulation.send(BOB, KIND_EDIT_METADATA, "nostr", &[]);
    assert_eq!(manage, Err(GroupRefusal::NotAllowed));
}
