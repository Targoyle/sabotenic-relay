use sabotenic_proto::Event;

use super::{
    Group, KIND_CREATE_GROUP, KIND_CREATE_INVITE, KIND_DELETE_EVENT, KIND_DELETE_GROUP,
    KIND_EDIT_METADATA, KIND_JOIN_REQUEST, KIND_LEAVE_REQUEST, KIND_PUT_USER, KIND_REMOVE_USER,
    KIND_UPDATE_PINS, Registry, tags,
};
use crate::config::Groups;

const UNITS_OF_SMALL_EVENT: usize = 12;
const UNITS_OF_IDENTIFIED_EVENT: usize = 10;
const BYTES_PER_UNIT: usize = 4096;
const BYTES_OF_EVENT: usize = 512;
const BYTES_OF_SMALL_ENTRIES: usize = 512;
const UNITS_OF_SMALL_ENTRIES: usize = 3;
const BYTES_OF_SHORT_TAG: usize = 32;
const BYTES_OF_USER: usize = 192;
const MOST_BYTES_PER_ESCAPED_BYTE: usize = 6;
const BYTES_OF_MEMBERSHIP_EVENT: usize = 4096;
const GROUPS_TOUCHED_BY_EDIT: usize = 3;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AddedCost {
    pub units: usize,
    pub bytes: usize,
}

impl Registry {
    pub fn cost_added_by(&self, event: &Event) -> AddedCost {
        let Ok(Some(id)) = tags::group_id(event, "h") else {
            return AddedCost::default();
        };
        let is_admitted = |group: &Group| {
            event.kind == KIND_JOIN_REQUEST && Self::admits(group, event).unwrap_or(false)
        };
        let group = self
            .group(id)
            .filter(|group| !self.conceals(group, &event.pubkey) || is_admitted(group));
        let members = group.map_or(0, |group| group.members.len());
        let admins = group.map_or(0, |group| group.admins().count());
        let children = group.map_or(0, |group| group.children.len());
        let of_members =
            UNITS_OF_SMALL_EVENT + units_of_users(members + 1) + units_of_users(admins + 1);
        let of_metadata = units_of_metadata(&self.settings);
        let added = match event.kind {
            KIND_PUT_USER | KIND_REMOVE_USER | KIND_JOIN_REQUEST | KIND_LEAVE_REQUEST => {
                AddedCost {
                    units: of_members,
                    bytes: BYTES_OF_MEMBERSHIP_EVENT,
                }
            }
            KIND_CREATE_GROUP => AddedCost {
                units: of_members + 2 * of_metadata + UNITS_OF_SMALL_EVENT,
                bytes: 2 * BYTES_OF_MEMBERSHIP_EVENT + of_metadata * BYTES_PER_UNIT,
            },
            KIND_EDIT_METADATA => AddedCost {
                units: GROUPS_TOUCHED_BY_EDIT * 2 * of_metadata,
                bytes: 0,
            },
            KIND_DELETE_GROUP => AddedCost {
                units: (children + 1) * 2 * of_metadata,
                bytes: 0,
            },
            KIND_UPDATE_PINS => AddedCost {
                units: 2 * units_of_pins(&self.settings),
                bytes: 0,
            },
            KIND_CREATE_INVITE | KIND_DELETE_EVENT => AddedCost::default(),
            _ => return AddedCost::default(),
        };
        AddedCost {
            units: added.units + UNITS_OF_SMALL_ENTRIES,
            bytes: added.bytes + BYTES_OF_SMALL_ENTRIES,
        }
    }

    pub fn cost_added_by_vanishing(&self, request: &Event) -> AddedCost {
        let groups = self.groups_left_by_vanishing(&request.pubkey);
        let units = groups.map(|group| {
            let invites = group.invites.values();
            let erased = invites.filter(|invite| invite.author == request.pubkey);
            UNITS_OF_SMALL_ENTRIES
                + erased.count()
                + units_of_users(group.members.len())
                + units_of_users(group.admins().count())
        });
        AddedCost {
            units: units.fold(0, usize::saturating_add),
            bytes: 0,
        }
    }
}

fn units_of_users(count: usize) -> usize {
    UNITS_OF_IDENTIFIED_EVENT + count + (BYTES_OF_EVENT + count * BYTES_OF_USER) / BYTES_PER_UNIT
}

fn units_of_metadata(settings: &Groups) -> usize {
    let texts = settings.max_name_bytes + settings.max_about_bytes + 2 * settings.max_url_bytes;
    let ids = (settings.max_children + 2) * (settings.max_id_bytes + BYTES_OF_SHORT_TAG);
    let kinds = settings.max_supported_kinds * BYTES_OF_SHORT_TAG;
    let bytes = BYTES_OF_EVENT + MOST_BYTES_PER_ESCAPED_BYTE * (texts + ids) + kinds;
    UNITS_OF_IDENTIFIED_EVENT + bytes / BYTES_PER_UNIT
}

fn units_of_pins(settings: &Groups) -> usize {
    let escaped = MOST_BYTES_PER_ESCAPED_BYTE * (settings.max_address_bytes + BYTES_OF_SHORT_TAG);
    let bytes = BYTES_OF_EVENT + settings.max_pins * 2 * escaped;
    UNITS_OF_IDENTIFIED_EVENT + settings.max_pins + bytes / BYTES_PER_UNIT
}
