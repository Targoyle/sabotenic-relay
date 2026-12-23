use proptest::collection::vec;
use proptest::prelude::*;
use proptest::sample::{Index, select, subsequence};
use sabotenic_proto::{KIND_VANISH, Pubkey, hex};

use super::simulation::*;
use crate::config::{Creators, Groups};
use crate::groups::*;

const USERS: [Pubkey; 5] = [OPERATOR, ALICE, BOB, CAROL, DAVE];
const GROUPS: [&str; 5] = ["a", "b", "c", "d", "e"];
const CODES: [&str; 3] = ["x", "y", "z"];
const KINDS: [u16; 13] = [
    9,
    KIND_PUT_USER,
    KIND_PUT_USER,
    KIND_REMOVE_USER,
    KIND_EDIT_METADATA,
    KIND_EDIT_METADATA,
    KIND_DELETE_EVENT,
    KIND_CREATE_GROUP,
    KIND_DELETE_GROUP,
    KIND_CREATE_INVITE,
    KIND_UPDATE_PINS,
    KIND_JOIN_REQUEST,
    KIND_LEAVE_REQUEST,
];
const TAG_NAMES: [&str; 18] = [
    "h",
    "p",
    "e",
    "a",
    "d",
    "code",
    "parent",
    "child",
    "previous",
    "name",
    "about",
    "picture",
    "private",
    "restricted",
    "hidden",
    "closed",
    "supported_kinds",
    "",
];

#[derive(Debug, Clone)]
struct Operation {
    author: Pubkey,
    kind: u16,
    group: &'static str,
    user: Pubkey,
    roles: Vec<&'static str>,
    flags: Vec<&'static str>,
    parent: Option<&'static str>,
    omits_children: bool,
    first_child: Index,
    code: &'static str,
    target: Index,
    pins: Vec<u8>,
    clock_step: u64,
    clock_error: i64,
    finishes_removal: bool,
}

prop_compose! {
    fn operation()(
        (author, user) in (select(&USERS[..]), select(&USERS[..])),
        kind in select(&KINDS[..]),
        (group, parent) in (select(&GROUPS[..]), prop::option::of(select(&GROUPS[..]))),
        roles in subsequence(vec!["admin", "moderator", "gardener"], 0..=3),
        flags in subsequence(vec!["private", "restricted", "hidden", "closed"], 0..=4),
        omits_children in prop::bool::weighted(0.1),
        (first_child, target) in any::<(Index, Index)>(),
        code in select(&CODES[..]),
        pins in vec(0..4u8, 0..4),
        clock_step in 0..3u64,
        clock_error in -20..20i64,
        finishes_removal in prop::bool::weighted(0.2),
    ) -> Operation {
        Operation {
            author, kind, group, user, roles, flags, parent, omits_children, first_child, code,
            target, pins, clock_step, clock_error, finishes_removal,
        }
    }
}

impl Operation {
    fn tags(&self, simulation: &Simulation) -> Vec<Tag> {
        match self.kind {
            KIND_PUT_USER | KIND_REMOVE_USER => vec![user_tag(self.user, &self.roles)],
            KIND_EDIT_METADATA => {
                let mut tags: Vec<_> = self.flags.iter().map(|flag| tag(&[flag])).collect();
                tags.extend(self.parent.map(|id| tag(&["parent", id])));
                tags.extend(self.children(simulation));
                tags
            }
            KIND_DELETE_EVENT if !simulation.stored.0.is_empty() => {
                let ids: Vec<_> = simulation.stored.0.keys().collect();
                vec![tag(&["e", &hex::encode(*self.target.get(&ids))])]
            }
            KIND_CREATE_INVITE | KIND_JOIN_REQUEST => vec![tag(&["code", self.code])],
            KIND_UPDATE_PINS => {
                let pins = self.pins.iter();
                pins.map(|pin| tag(&["e", &hex::encode(&[*pin; 32])]))
                    .collect()
            }
            _ => vec![],
        }
    }

    fn children(&self, simulation: &Simulation) -> Vec<Tag> {
        let group = simulation.registry.group(self.group);
        let children = group.map(Group::children).unwrap_or_default();
        if children.is_empty() || self.omits_children {
            return vec![];
        }
        let mut children: Vec<_> = children
            .iter()
            .map(|id| tag(&["child", id.as_str()]))
            .collect();
        let first = self.first_child.index(children.len());
        children.rotate_left(first);
        children
    }

    fn run(self, simulation: &mut Simulation) {
        simulation.now += self.clock_step;
        if self.finishes_removal {
            simulation.finish_removal(self.group);
        }
        let mut tags = vec![tag(&["h", self.group])];
        tags.extend(self.tags(simulation));
        let mut event = simulation.event(self.author, self.kind, tags);
        event.created_at = event.created_at.saturating_add_signed(self.clock_error);
        let _ = simulation.submit(event);
    }
}

fn small_limits() -> Groups {
    Groups {
        creators: Creators::Anyone,
        max_groups: 4,
        max_members: 4,
        max_admins: 2,
        max_children: 2,
        max_invites: 2,
        max_pins: 2,
        ..Groups::default()
    }
}

fn value() -> impl Strategy<Value = String> {
    prop_oneof![
        select(&GROUPS[..]).prop_map(str::to_owned),
        select(&USERS[..]).prop_map(|user| hex::encode(&user)),
        select(vec!["admin", "moderator", "", "9", "00000000"]).prop_map(str::to_owned),
        any::<String>(),
    ]
}

fn arbitrary_tag() -> impl Strategy<Value = Tag> {
    (select(&TAG_NAMES[..]), vec(value(), 0..4)).prop_map(|(name, values)| {
        let mut tag = tag(&[name]);
        tag.extend(values);
        tag
    })
}

proptest! {
    #[test]
    fn 操作をどの順に実行しても_木とメンバーと発行した状態は矛盾しない(
        operations in vec(operation(), 1..120),
    ) {
        let mut simulation = Simulation::with(small_limits());
        for operation in operations {
            operation.run(&mut simulation);
        }
        simulation.check_restoring();
    }

    #[test]
    fn 消去の依頼が混ざっても_記録から同じ状態を再現できる(
        operations in vec((operation(), prop::bool::weighted(0.1)), 1..120),
    ) {
        let mut simulation = Simulation::with(small_limits());
        for (mut operation, asks_to_vanish) in operations {
            if asks_to_vanish {
                operation.kind = KIND_VANISH;
            }
            operation.run(&mut simulation);
            simulation.check_restoring();
        }
    }

    #[test]
    fn 任意のタグと時刻を送っても_panic_せず状態は矛盾しない(
        events in vec(
            (
                select(&USERS[..]),
                prop_oneof![select(&KINDS[..]), 8999..9024u16, 38999..39007u16],
                prop_oneof![Just(NOW), any::<u64>()],
                vec(arbitrary_tag(), 0..6),
            ),
            1..40,
        ),
    ) {
        let mut simulation = Simulation::with(small_limits());
        for id in ["a", "b"] {
            simulation.send(ALICE, KIND_CREATE_GROUP, id, &[]).unwrap();
        }
        for (author, kind, created_at, tags) in events {
            let mut event = simulation.event(author, kind, tags);
            event.created_at = created_at.min(NOW + 900);
            let _ = simulation.submit(event);
        }
    }
}
