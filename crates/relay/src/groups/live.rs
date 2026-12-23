use std::sync::{Arc, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use sabotenic_proto::Pubkey;
use sabotenic_store::{GroupRules, Visibility};

use super::Registry;

#[derive(Debug)]
pub struct LiveGroups {
    states: RwLock<States>,
}

#[derive(Debug)]
struct States {
    settled: Arc<Registry>,
    upcoming: Option<Arc<Registry>>,
}

impl LiveGroups {
    pub fn new(registry: Registry) -> Self {
        Self {
            states: RwLock::new(States {
                settled: Arc::new(registry),
                upcoming: None,
            }),
        }
    }

    pub fn settled(&self) -> Arc<Registry> {
        Arc::clone(&self.read().settled)
    }

    pub(super) fn announce(&self, upcoming: &Arc<Registry>) {
        self.write().upcoming = Some(Arc::clone(upcoming));
    }

    pub(super) fn settle(&self) {
        let mut states = self.write();
        if let Some(upcoming) = states.upcoming.take() {
            states.settled = upcoming;
        }
    }

    pub(super) fn withdraw(&self) {
        self.write().upcoming = None;
    }

    fn read(&self) -> RwLockReadGuard<'_, States> {
        self.states.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> RwLockWriteGuard<'_, States> {
        self.states.write().unwrap_or_else(PoisonError::into_inner)
    }
}

impl GroupRules for LiveGroups {
    fn can_read(&self, readers: &[Pubkey], kind: u16, author: &Pubkey, tag: (u8, &[u8])) -> bool {
        let states = self.read();
        let allows = |registry: &Registry| registry.can_read_tag(readers, kind, author, tag);
        allows(&states.settled) && states.upcoming.as_deref().is_none_or(allows)
    }

    fn visibility(
        &self,
        readers: &[Pubkey],
        kinds: Option<&[u16]>,
        tag: (u8, &[u8]),
    ) -> Visibility {
        let states = self.read();
        let settled = states.settled.visibility(readers, kinds, tag);
        let upcoming = states.upcoming.as_deref();
        match upcoming.map(|upcoming| upcoming.visibility(readers, kinds, tag)) {
            Some(upcoming) if upcoming != settled => Visibility::Partial,
            _ => settled,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::groups::tests::simulation::{ALICE, BOB, CAROL, Simulation, tag, user_tag};
    use crate::groups::{KIND_EDIT_METADATA, KIND_PUT_USER, KIND_REMOVE_USER};

    fn registry_with(member: Option<Pubkey>) -> Registry {
        let mut simulation = Simulation::with_groups(&["a"]);
        let private = [tag(&["private"])];
        let send = &mut |kind, tags: &[_]| simulation.send(ALICE, kind, "a", tags).unwrap();
        send(KIND_EDIT_METADATA, &private);
        if let Some(member) = member {
            send(KIND_PUT_USER, &[user_tag(member, &[])]);
        }
        simulation.registry
    }

    #[test]
    fn 保存が確定するまでの間は_前後のどちらの状態でも読める人だけに渡す() {
        let post = |live: &LiveGroups, reader| live.can_read(&[reader], 1, &ALICE, (b'h', b"a"));
        let live = LiveGroups::new(registry_with(Some(BOB)));
        let reads = |live: &LiveGroups| [ALICE, BOB, CAROL].map(|reader| post(live, reader));
        assert_eq!(reads(&live), [true, true, false]);

        live.announce(&Arc::new(registry_with(Some(CAROL))));
        assert_eq!(reads(&live), [true, false, false]);
        let visibility = live.visibility(&[BOB], Some(&[1]), (b'h', b"a"));
        assert_eq!(visibility, Visibility::Partial);
        live.withdraw();
        assert_eq!(reads(&live), [true, true, false]);

        live.announce(&Arc::new(registry_with(Some(CAROL))));
        live.settle();
        assert_eq!(reads(&live), [true, false, true]);
        assert_eq!(live.settled().count(), 1);
    }

    #[test]
    fn 除外すると_除外された人だけが読めなくなる() {
        let mut simulation = Simulation::with_groups(&["a"]);
        let private = [tag(&["private"])];
        simulation
            .send(ALICE, KIND_EDIT_METADATA, "a", &private)
            .unwrap();
        for kind in [KIND_PUT_USER, KIND_REMOVE_USER] {
            simulation
                .send(ALICE, kind, "a", &[user_tag(BOB, &[])])
                .unwrap();
            let registry = &simulation.registry;
            let reads = |reader| registry.can_read_tag(&[reader], 1, &ALICE, (b'h', b"a"));
            assert_eq!(reads(BOB), kind == KIND_PUT_USER);
            assert!(reads(ALICE) && !reads(CAROL));
        }
    }
}
