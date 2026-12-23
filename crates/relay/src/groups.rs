mod change;
mod group;
mod id;
mod invite;
mod metadata;
mod pin;
mod refusal;
mod registry;
mod roles;
mod tags;
#[cfg(test)]
mod tests;

use std::ops::RangeInclusive;

pub use change::{Change, Draft, StaleChange};
pub use group::Group;
pub use id::GroupId;
pub use metadata::Metadata;
pub use pin::Pin;
pub use refusal::GroupRefusal;
pub use registry::{Circumstances, Registry, StoredEvents, Target};
pub use roles::Roles;

pub const KIND_PUT_USER: u16 = 9000;
pub const KIND_REMOVE_USER: u16 = 9001;
pub const KIND_EDIT_METADATA: u16 = 9002;
pub const KIND_DELETE_EVENT: u16 = 9005;
pub const KIND_CREATE_GROUP: u16 = 9007;
pub const KIND_DELETE_GROUP: u16 = 9008;
pub const KIND_CREATE_INVITE: u16 = 9009;
pub const KIND_UPDATE_PINS: u16 = 9010;
pub const KIND_JOIN_REQUEST: u16 = 9021;
pub const KIND_LEAVE_REQUEST: u16 = 9022;
pub const KIND_GROUP_METADATA: u16 = 39000;
pub const KIND_GROUP_ADMINS: u16 = 39001;
pub const KIND_GROUP_MEMBERS: u16 = 39002;
pub const KIND_GROUP_ROLES: u16 = 39003;
pub const KIND_GROUP_PINS: u16 = 39005;

pub const MODERATION_KINDS: RangeInclusive<u16> = 9000..=9020;
pub const STATE_KINDS: RangeInclusive<u16> = 39000..=39005;

pub fn is_management_kind(kind: u16) -> bool {
    MODERATION_KINDS.contains(&kind) || matches!(kind, KIND_JOIN_REQUEST | KIND_LEAVE_REQUEST)
}
