#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum GroupRefusal {
    #[error("invalid: the event has no {tag} tag with a value")]
    MissingTag { tag: &'static str },
    #[error("invalid: the event has more than one {tag} tag")]
    RepeatedTag { tag: &'static str },
    #[error("invalid: the {tag} tag has a malformed value")]
    MalformedTag { tag: &'static str },
    #[error("invalid: the {tag} tag is longer than {max_bytes} bytes")]
    LongTag { tag: &'static str, max_bytes: usize },
    #[error("invalid: the group id must have 1 to {max_bytes} bytes and no control characters")]
    InvalidGroupId { max_bytes: usize },
    #[error("invalid: the group does not exist on this relay")]
    UnknownGroup,
    #[error("invalid: the event is too old to be sent to a group")]
    TooOld,
    #[error("invalid: moderation events must not have an expiration tag")]
    Expiring,
    #[error("invalid: the previous tag refers to an event that this relay does not have")]
    UnknownPrevious,
    #[error("blocked: group state events are only created by this relay")]
    StateEvent,
    #[error("blocked: this relay does not support this moderation event")]
    UnsupportedModeration,
    #[error("blocked: this relay does not support live audio and video in groups")]
    LiveKit,
    #[error("blocked: at most {max} {what} are allowed")]
    TooMany { what: &'static str, max: usize },
    #[error("restricted: only members can write to this group")]
    MembersOnly,
    #[error("blocked: this group does not support events of this kind")]
    UnsupportedKind,
    #[error("restricted: your role in this group does not allow this action")]
    NotAllowed,
    #[error("restricted: you are not allowed to create groups on this relay")]
    CreationNotAllowed,
    #[error("duplicate: the group already exists")]
    GroupExists,
    #[error(
        "blocked: the events of a deleted group with this id are still being removed; try again later"
    )]
    GroupBeingRemoved,
    #[error("invalid: the user is not a member of this group")]
    NotAMember,
    #[error("duplicate: you are already a member of this group")]
    AlreadyMember,
    #[error("rate-limited: the group is changing too quickly; try again later")]
    TooFast,
    #[error("restricted: this group is closed; joining requires a valid invite code")]
    Closed,
    #[error(
        "restricted: the group must keep at least one admin; appoint another admin or delete the group"
    )]
    LastAdmin,
    #[error("invalid: the event to delete was not found in this group")]
    UnknownTarget,
    #[error("blocked: moderation events cannot be deleted")]
    ModerationTarget,
    #[error("duplicate: the invite code already exists")]
    InviteExists,
    #[error("invalid: the pin list has the same entry more than once")]
    RepeatedPin,
    #[error("invalid: the parent group does not exist on this relay")]
    UnknownParent,
    #[error("restricted: you must also be an admin of the parent group")]
    NotAdminOfParent,
    #[error("invalid: the parent group is this group or one of its descendants")]
    Cycle,
    #[error("invalid: the child tags must list every child of the group exactly once")]
    WrongChildren,
}

impl GroupRefusal {
    pub fn name_in_log(&self) -> &'static str {
        match self {
            Self::MissingTag { .. } => "group_missing_tag",
            Self::RepeatedTag { .. } => "group_repeated_tag",
            Self::MalformedTag { .. } => "group_malformed_tag",
            Self::LongTag { .. } => "group_long_tag",
            Self::InvalidGroupId { .. } => "group_invalid_id",
            Self::UnknownGroup => "group_unknown",
            Self::TooOld => "group_event_too_old",
            Self::Expiring => "group_expiring_moderation",
            Self::UnknownPrevious => "group_unknown_previous",
            Self::StateEvent => "group_state_event",
            Self::UnsupportedModeration => "group_unsupported_moderation",
            Self::LiveKit => "group_livekit",
            Self::TooMany { .. } => "group_limit",
            Self::MembersOnly => "group_members_only",
            Self::UnsupportedKind => "group_unsupported_kind",
            Self::NotAllowed => "group_not_allowed",
            Self::CreationNotAllowed => "group_creation_not_allowed",
            Self::GroupExists => "group_exists",
            Self::GroupBeingRemoved => "group_being_removed",
            Self::NotAMember => "group_not_a_member",
            Self::AlreadyMember => "group_already_member",
            Self::TooFast => "group_too_fast",
            Self::Closed => "group_closed",
            Self::LastAdmin => "group_last_admin",
            Self::UnknownTarget => "group_unknown_target",
            Self::ModerationTarget => "group_moderation_target",
            Self::InviteExists => "group_invite_exists",
            Self::RepeatedPin => "group_repeated_pin",
            Self::UnknownParent => "group_unknown_parent",
            Self::NotAdminOfParent => "group_not_admin_of_parent",
            Self::Cycle => "group_cycle",
            Self::WrongChildren => "group_wrong_children",
        }
    }
}
