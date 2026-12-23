use sabotenic_proto::Pubkey;

use super::simulation::*;
use crate::config::{Creators, Groups};
use crate::groups::*;

const UNITS_PER_SEC_PER_IP: usize = 500;

fn nth(n: u32) -> Pubkey {
    let mut pubkey = [0; 32];
    pubkey[..4].copy_from_slice(&n.to_be_bytes());
    pubkey
}

fn group_of(members: u32) -> Simulation {
    let mut simulation = Simulation::with(Groups {
        creators: Creators::Anyone,
        ..Groups::default()
    });
    simulation.send(ALICE, KIND_CREATE_GROUP, "a", &[]).unwrap();
    for n in 2..=members {
        let user = user_tag(nth(n), &[]);
        simulation.now += 1;
        simulation.send(ALICE, KIND_PUT_USER, "a", &[user]).unwrap();
    }
    (simulation.charged, simulation.written) = (0, 0);
    simulation
}

#[test]
fn 参加の申請が引き起こす書き直しは_送った接続元の書き込み量に数え_上限を超えられない() {
    for (members, most_per_sec) in [(1, 15.0), (100, 4.0), (999, 0.5)] {
        let mut simulation = group_of(members);
        simulation.send(BOB, KIND_JOIN_REQUEST, "a", &[]).unwrap();
        let (charged, written) = (simulation.charged, simulation.written);
        assert!(
            written <= charged && charged <= written + 40,
            "{written} {charged}"
        );
        let per_sec = UNITS_PER_SEC_PER_IP as f64 / charged as f64;
        assert!(per_sec <= most_per_sec, "{members} {per_sec}");
    }
}

#[test]
fn 申請者から隠したグループと_存在しないグループでは_書き込み量の見積もりが同じ() {
    let mut simulation = group_of(500);
    let edit = [tag(&["hidden"]), tag(&["closed"])];
    simulation
        .send(ALICE, KIND_EDIT_METADATA, "a", &edit)
        .unwrap();
    for kind in (9000..=9022).chain([1, 5]) {
        let costs = ["a", "b"].map(|group| {
            let event = simulation.event(BOB, kind, vec![tag(&["h", group])]);
            simulation.registry.cost_added_by(&event)
        });
        assert_eq!(costs[0], costs[1], "{kind}");
        let event = simulation.event(ALICE, KIND_LEAVE_REQUEST, vec![tag(&["h", "a"])]);
        assert!(simulation.registry.cost_added_by(&event).units > 500);
    }
}
