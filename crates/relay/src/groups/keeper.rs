use std::sync::Arc;

use sabotenic_proto::signing::SigningKey;
use sabotenic_proto::{Event, EventView, Id, Pubkey};
use sabotenic_store::{
    Addition, Consequences, Fate, Judge, Progress, Record, Removal, Store, StoreError, Stored,
    TagSweep, WriteItem,
};

use super::ledger::{self, GROUP_TAG};
use super::{
    Change, Circumstances, Draft, GroupId, GroupRefusal, KIND_DELETE_GROUP, LiveGroups, Registry,
    STATE_KINDS, State, StoredEvents, Target,
};
use crate::flow::{EventBody, LiveEvent};
use crate::memory::MemoryTotal;
use crate::publisher::{StateDraft, StatePublisher, Subject, sign};

const IDENTIFIER_TAG: u8 = b'd';

pub struct GroupKeeper {
    live: Arc<LiveGroups>,
    key: SigningKey,
    publisher: StatePublisher,
    send_memory: MemoryTotal,
    now: u64,
    working: Arc<Registry>,
    has_changed: bool,
    decided: Option<Change>,
    additions: Vec<LiveEvent>,
    states: Vec<State>,
    removal: Option<GroupRemoval>,
}

struct GroupRemoval {
    id: GroupId,
    events: Option<TagSweep>,
    states: Option<TagSweep>,
}

pub struct Seen<'a, 's, 't> {
    pub stored: Stored<'s, 't>,
    pub registry: &'a Registry,
    pub author: Pubkey,
}

impl StoredEvents for Seen<'_, '_, '_> {
    fn target(&self, id: &Id) -> Option<Target> {
        let record = unless_failed(self.stored.event(id))??;
        let mut groups = record.indexed_tags().filter(|(name, _)| *name == GROUP_TAG);
        let group = groups.next();
        Some(Target {
            kind: record.kind(),
            group: group.and_then(|(_, id)| String::from_utf8(id.to_vec()).ok()),
        })
    }

    fn has_id_starting_with(&self, prefix: [u8; 4]) -> bool {
        let Some(mut found) = unless_failed(self.stored.events_with_id_prefix(&prefix)) else {
            return false;
        };
        found.any(|record| {
            unless_failed(record)
                .is_some_and(|record| self.registry.can_read(&[self.author], &record))
        })
    }
}

fn unless_failed<T>(result: Result<T, StoreError>) -> Option<T> {
    result
        .inspect_err(|error| tracing::error!(%error, "cannot read the stored events of a group"))
        .ok()
}

impl GroupKeeper {
    pub fn new(
        live: Arc<LiveGroups>,
        key: SigningKey,
        publisher: StatePublisher,
        send_memory: MemoryTotal,
    ) -> Self {
        Self {
            working: live.settled(),
            live,
            key,
            publisher,
            send_memory,
            now: 0,
            has_changed: false,
            decided: None,
            additions: Vec::new(),
            states: Vec::new(),
            removal: None,
        }
    }

    pub fn having_published_all_states(mut self, now: u64) -> Self {
        self.states = Arc::make_mut(&mut self.working).renewed_states(now);
        self.live.announce(&self.working);
        self.has_changed = true;
        self.settle();
        self
    }

    pub fn at(&mut self, now: u64) -> &mut Self {
        self.now = now;
        self
    }

    pub fn settle(&mut self) -> Vec<LiveEvent> {
        if self.has_changed {
            self.live.settle();
            self.has_changed = false;
        }
        for state in self.states.drain(..) {
            self.publisher.publish_state(draft_of(state));
        }
        std::mem::take(&mut self.additions)
    }

    pub fn is_removing(&self) -> bool {
        self.working.groups_being_removed().next().is_some()
    }

    pub fn remove_some(&mut self, store: &Store, most: usize) -> Result<Progress, StoreError> {
        let removal = match self.removal.take().or_else(|| self.next_removal()) {
            Some(removal) => self.removal.insert(removal),
            None => return Ok(Progress::Done),
        };
        let tag = (GROUP_TAG, removal.id.as_str().as_bytes());
        let deleted_at = self.working.deleted_at(&removal.id);
        let fate_of = |record: &Record<'_>| match record.kind() {
            KIND_DELETE_GROUP => Fate::Kept,
            _ if deleted_at.is_some_and(|at| record.created_at() <= at) => Fate::Removed,
            _ => Fate::RemovedForGood,
        };
        if let Some(events) = &mut removal.events {
            if store.discard_tagged(events, most, fate_of)? == Progress::Done {
                removal.events = None;
            }
        } else if let Some(states) = &mut removal.states {
            let fate_of = |record: &Record<'_>| match STATE_KINDS.contains(&record.kind()) {
                true => Fate::Removed,
                false => Fate::Kept,
            };
            if store.discard_tagged(states, most, fate_of)? == Progress::Done {
                removal.states = None;
            }
        } else if store.forget_ledger(tag, most)? == Progress::Done {
            Arc::make_mut(&mut self.working).finish_removal(removal.id.as_str());
            self.removal = None;
            self.live.announce(&self.working);
            self.live.settle();
        }
        Ok(match self.is_removing() {
            true => Progress::More,
            false => Progress::Done,
        })
    }

    pub fn forget_old_deletions(&mut self, store: &Store, now: u64) -> Result<(), StoreError> {
        let old = self.working.old_deletions(now);
        if old.is_empty() {
            return Ok(());
        }
        let entries: Vec<_> = old.iter().map(ledger::without_deletion).collect();
        store.write_ledger(&entries)?;
        Arc::make_mut(&mut self.working).forget_deletions(&old);
        self.live.announce(&self.working);
        self.live.settle();
        Ok(())
    }

    fn next_removal(&self) -> Option<GroupRemoval> {
        let id = self.working.groups_being_removed().next()?.clone();
        let sweep = |name| Some(TagSweep::new(name, id.as_str().as_bytes()));
        let (events, states) = (sweep(GROUP_TAG), sweep(IDENTIFIER_TAG));
        Some(GroupRemoval { id, events, states })
    }

    fn judge_state_of_relay(&self, event: &Event) -> Result<Consequences, GroupRefusal> {
        let group = self.working.group(event.d_tag());
        match group.is_some_and(|group| event.created_at <= group.published_at) {
            true => Ok(Consequences::default()),
            false => Err(GroupRefusal::UnknownGroup),
        }
    }

    fn removals_after(&self, change: &Change) -> Vec<Removal> {
        let states_of = |id: &str| {
            let identifier = id.to_owned();
            let pubkey = self.key.pubkey();
            STATE_KINDS.map(move |kind| Removal::Address {
                kind,
                pubkey,
                identifier: identifier.clone(),
            })
        };
        let event = change.event_to_delete().map(|id| Removal::Event(*id));
        let states = change.deleted_group().map(|id| states_of(id.as_str()));
        event
            .into_iter()
            .chain(states.into_iter().flatten())
            .collect()
    }

    fn sign_record(&self, draft: &Draft) -> Addition {
        let event = sign(
            &self.key,
            draft.created_at,
            draft.kind,
            draft.tags.clone(),
            String::new(),
        );
        let mut json = Vec::new();
        event.write_json(&mut json);
        Addition { event, json }
    }
}

fn draft_of(state: State) -> StateDraft {
    StateDraft {
        subject: Subject::Address {
            kind: state.kind,
            identifier: state.id.as_str().to_owned(),
        },
        kind: state.kind,
        created_at: state.created_at,
        tags: Box::new(move || state.tags()),
    }
}

impl Judge for GroupKeeper {
    type Refusal = GroupRefusal;

    fn start_over(&mut self) {
        if self.has_changed {
            self.live.withdraw();
            self.working = self.live.settled();
            self.has_changed = false;
        }
        self.decided = None;
        self.additions.clear();
        self.states.clear();
    }

    fn judge(
        &mut self,
        item: WriteItem<'_>,
        stored: &Stored<'_, '_>,
    ) -> Result<Consequences, GroupRefusal> {
        self.decided = None;
        let event = item.event_to_store();
        if STATE_KINDS.contains(&event.kind) && event.pubkey == self.key.pubkey() {
            return self.judge_state_of_relay(event);
        }
        let change = match item.asks_to_vanish() {
            true => self.working.decide_vanishing(event, self.now),
            false => {
                let seen = Seen {
                    stored: *stored,
                    registry: &self.working,
                    author: event.pubkey,
                };
                let circumstances = Circumstances {
                    now: self.now,
                    author_is_relay_member: false,
                    stored: &seen,
                };
                self.working.decide(event, &circumstances)?
            }
        };
        if change.is_nothing() {
            return Ok(Consequences::default());
        }
        let announcements = change.announcements().iter();
        let consequences = Consequences {
            entries: ledger::entries_of(&change, &self.working),
            additions: announcements.map(|draft| self.sign_record(draft)).collect(),
            removals: self.removals_after(&change),
        };
        self.decided = Some(change);
        Ok(consequences)
    }

    fn note_stored(&mut self, consequences: Consequences) {
        let Some(change) = self.decided.take() else {
            return;
        };
        self.states.extend(change.states().iter().cloned());
        if let Err(error) = Arc::make_mut(&mut self.working).apply(change) {
            tracing::error!(%error, "cannot change the state of a group");
        }
        self.has_changed = true;
        for Addition { event, json } in consequences.additions {
            self.additions.push(LiveEvent {
                body: EventBody::from_json(json, &self.send_memory),
                event,
            });
        }
    }

    fn before_commit(&mut self) {
        if self.has_changed {
            self.live.announce(&self.working);
        }
    }
}
