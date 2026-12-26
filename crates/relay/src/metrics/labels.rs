use sabotenic_proto::{ClientMessage, MessageErrorKind, VerifyError};

use crate::access_log::EventResult;
use crate::groups::GroupRefusal;
use crate::load::OverLimit;
use crate::management::{CallRefusal, ChangeResult};
use crate::membership::MalformedRequest;
use crate::quota::StorageRefusal;
use crate::refused_events::EventRefusal;

pub trait Label: Copy + 'static {
    const ALL: &'static [Self];

    fn text(self) -> &'static str;
}

macro_rules! labels {
    ($(enum $name:ident { $($variant:ident => $text:literal,)+ })+) => {
        $(
            #[derive(Debug, Clone, Copy, PartialEq, Eq)]
            pub enum $name {
                $($variant,)+
            }

            impl $name {
                pub const COUNT: usize = <Self as Label>::ALL.len();

                pub const fn name(self) -> &'static str {
                    match self {
                        $(Self::$variant => $text,)+
                    }
                }
            }

            impl Label for $name {
                const ALL: &'static [Self] = &[$(Self::$variant,)+];

                fn text(self) -> &'static str {
                    self.name()
                }
            }
        )+
    };
}

labels! {
    enum ConnectionRefusal {
        RelayFull => "relay_full",
        SourceFull => "source_full",
        SourceUnknown => "source_unknown",
        SourceBlocked => "source_blocked",
        Country => "country",
        HandshakeTimedOut => "handshake_timed_out",
        HandshakeBroken => "handshake_broken",
    }

    enum ConnectionEnd {
        Closed => "closed",
        PeerLeft => "peer_left",
        Broken => "broken",
        TooSlow => "too_slow",
        CloseTimedOut => "close_timed_out",
        Aborted => "aborted",
    }

    enum HttpStatus {
        SwitchingProtocols => "101",
        Ok => "200",
        NoContent => "204",
        BadRequest => "400",
        Unauthorized => "401",
        Forbidden => "403",
        NotFound => "404",
        MethodNotAllowed => "405",
        LengthRequired => "411",
        BodyTooLarge => "413",
        UnsupportedMediaType => "415",
        UpgradeRequired => "426",
        TooManyRequests => "429",
        HeadTooLarge => "431",
        InternalError => "500",
        Unavailable => "503",
        Other => "other",
    }

    enum MessageType {
        Event => "EVENT",
        Req => "REQ",
        Count => "COUNT",
        Close => "CLOSE",
        Auth => "AUTH",
        NegOpen => "NEG-OPEN",
        NegMsg => "NEG-MSG",
        NegClose => "NEG-CLOSE",
        Unknown => "unknown",
        Binary => "binary",
    }

    enum EventOutcome {
        Stored => "stored",
        Replaced => "replaced",
        Duplicate => "duplicate",
        Broadcast => "broadcast",
        Refused => "refused",
        Failed => "failed",
        Joined => "joined",
        Left => "left",
    }

    enum RefusalReason {
        AuthRequired => "auth_required",
        CreatedAtTooOld => "created_at_too_old",
        CreatedAtTooNew => "created_at_too_new",
        AuthEvent => "auth_event",
        OnlyFromTheRelay => "only_from_the_relay",
        AuthorIsTheRelay => "author_is_the_relay",
        EventBanned => "event_banned",
        PubkeyBanned => "pubkey_banned",
        PubkeyNotAllowed => "pubkey_not_allowed",
        KindNotAllowed => "kind_not_allowed",
        Protected => "protected",
        ProtectedRepost => "protected_repost",
        ProtectedAuthRequired => "protected_auth_required",
        ProtectedNotTheAuthor => "protected_not_the_author",
        AppDataAuthRequired => "app_data_auth_required",
        ContentTooLong => "content_too_long",
        DataUrl => "data_url",
        Expired => "expired",
        NotForThisRelay => "not_for_this_relay",
        GroupMissingTag => "group_missing_tag",
        GroupRepeatedTag => "group_repeated_tag",
        GroupMalformedTag => "group_malformed_tag",
        GroupLongTag => "group_long_tag",
        GroupInvalidId => "group_invalid_id",
        GroupUnknown => "group_unknown",
        GroupEventTooOld => "group_event_too_old",
        GroupEventBeforeGroup => "group_event_before_group",
        GroupEventBeforeDelete => "group_event_before_delete",
        GroupExpiringModeration => "group_expiring_moderation",
        GroupUnknownPrevious => "group_unknown_previous",
        GroupStateEvent => "group_state_event",
        GroupUnsupportedAction => "group_unsupported_action",
        GroupLivekit => "group_livekit",
        GroupLimit => "group_limit",
        GroupMembersOnly => "group_members_only",
        GroupUnsupportedKind => "group_unsupported_kind",
        GroupNotAllowed => "group_not_allowed",
        GroupCreationRefused => "group_creation_refused",
        GroupExists => "group_exists",
        GroupBeingRemoved => "group_being_removed",
        GroupNotAMember => "group_not_a_member",
        GroupAlreadyMember => "group_already_member",
        GroupTooFast => "group_too_fast",
        GroupClosed => "group_closed",
        GroupLastAdmin => "group_last_admin",
        GroupUnknownTarget => "group_unknown_target",
        GroupModerationTarget => "group_moderation_target",
        GroupInviteExists => "group_invite_exists",
        GroupRepeatedPin => "group_repeated_pin",
        GroupUnknownParent => "group_unknown_parent",
        GroupNotAdminOfParent => "group_not_admin_of_parent",
        GroupCycle => "group_cycle",
        GroupWrongChildren => "group_wrong_children",
        GroupAuthRequired => "group_auth_required",
        GroupNotTheAuthor => "group_not_the_author",
        Malformed => "malformed",
        IdMismatch => "id_mismatch",
        InvalidPubkey => "invalid_pubkey",
        InvalidSignature => "invalid_signature",
        ProofOfWork => "proof_of_work",
        RateLimited => "rate_limited",
        WriteRateLimited => "write_rate_limited",
        DailyStorageLimited => "daily_storage_limited",
        StorageScarce => "storage_scarce",
        Superseded => "superseded",
        Deleted => "deleted",
        Vanished => "vanished",
        VanishLimit => "vanish_limit",
        StorageFull => "storage_full",
        MembershipAuthRequired => "membership_auth_required",
        MembershipWrongTime => "membership_wrong_time",
        MembershipNoClaim => "membership_no_claim",
        MembershipNotProtected => "membership_not_protected",
        WrongClaim => "wrong_claim",
        MemberListFull => "member_list_full",
    }

    enum AuthenticationFailure {
        NotSupported => "not_supported",
        NoChallenge => "no_challenge",
        WrongKind => "wrong_kind",
        WrongTime => "wrong_time",
        WrongChallenge => "wrong_challenge",
        WrongRelay => "wrong_relay",
        TooManyPubkeys => "too_many_pubkeys",
        IdMismatch => "id_mismatch",
        InvalidPubkey => "invalid_pubkey",
        InvalidSignature => "invalid_signature",
        RateLimited => "rate_limited",
        Malformed => "malformed",
    }

    enum ClosedReason {
        AuthRequired => "auth_required",
        RateLimited => "rate_limited",
        Malformed => "malformed",
        Unsupported => "unsupported",
        SubscriptionIdTooLong => "subscription_id_too_long",
        RequestTooHeavy => "request_too_heavy",
        RestrictedReading => "restricted_reading",
        TooManySubscriptions => "too_many_subscriptions",
        ConnectionTooHeavy => "connection_too_heavy",
        SourceTooHeavy => "source_too_heavy",
        SourceMemoryFull => "source_memory_full",
        NetworkMemoryFull => "network_memory_full",
        SubscriptionMemoryFull => "subscription_memory_full",
        TooMuchWork => "too_much_work",
        TooManyHeldEvents => "too_many_held_events",
        ReadFailed => "read_failed",
    }

    enum SyncRefusalReason {
        AuthRequired => "auth_required",
        RateLimited => "rate_limited",
        Malformed => "malformed",
        Unsupported => "unsupported",
        SubscriptionIdTooLong => "subscription_id_too_long",
        RequestTooHeavy => "request_too_heavy",
        RestrictedReading => "restricted_reading",
        TooManySyncs => "too_many_syncs",
        ConnectionTooHeavy => "connection_too_heavy",
        SourceTooHeavy => "source_too_heavy",
        MemoryFull => "memory_full",
        SourceMemoryFull => "source_memory_full",
        TooManyRecords => "too_many_records",
        TooMuchWork => "too_much_work",
        ReadFailed => "read_failed",
        NotOpen => "not_open",
        OutOfTurn => "out_of_turn",
        TimedOut => "timed_out",
    }

    enum ManagementResult {
        Answered => "answered",
        Changed => "changed",
        ChangeRefused => "change_refused",
        ChangeNotSaved => "change_not_saved",
        NotErased => "not_erased",
        Invalid => "invalid",
        Unauthorized => "unauthorized",
        TooManyFailures => "too_many_failures",
    }

    enum ProfileNotice {
        Sent => "sent",
        Dropped => "dropped",
    }

    enum WriteQueueShare {
        Source => "source",
        Network => "network",
        Relay => "relay",
    }

    enum MemoryUse {
        Send => "send",
        SubscriptionsAndQueries => "subscriptions_and_queries",
        WriteQueue => "write_queue",
        Syncs => "syncs",
    }
}

impl From<u16> for HttpStatus {
    fn from(status: u16) -> Self {
        match status {
            101 => Self::SwitchingProtocols,
            200 => Self::Ok,
            204 => Self::NoContent,
            400 => Self::BadRequest,
            401 => Self::Unauthorized,
            403 => Self::Forbidden,
            404 => Self::NotFound,
            405 => Self::MethodNotAllowed,
            411 => Self::LengthRequired,
            413 => Self::BodyTooLarge,
            415 => Self::UnsupportedMediaType,
            426 => Self::UpgradeRequired,
            429 => Self::TooManyRequests,
            431 => Self::HeadTooLarge,
            500 => Self::InternalError,
            503 => Self::Unavailable,
            _ => Self::Other,
        }
    }
}

impl From<&ClientMessage> for MessageType {
    fn from(message: &ClientMessage) -> Self {
        match message {
            ClientMessage::Event(_) => Self::Event,
            ClientMessage::Req(_) => Self::Req,
            ClientMessage::Count(_) => Self::Count,
            ClientMessage::Close(_) => Self::Close,
            ClientMessage::Auth(_) => Self::Auth,
            ClientMessage::NegOpen(_) => Self::NegOpen,
            ClientMessage::NegMsg(_) => Self::NegMsg,
            ClientMessage::NegClose(_) => Self::NegClose,
        }
    }
}

impl MessageType {
    pub fn of_unreadable(label: Option<&str>) -> Self {
        Self::ALL
            .iter()
            .copied()
            .filter(|known| !matches!(known, Self::Unknown | Self::Binary))
            .find(|known| label == Some(known.name()))
            .unwrap_or(Self::Unknown)
    }
}

impl From<MessageErrorKind> for ClosedReason {
    fn from(kind: MessageErrorKind) -> Self {
        match kind.is_unsupported() {
            true => Self::Unsupported,
            false => Self::Malformed,
        }
    }
}

impl From<MessageErrorKind> for SyncRefusalReason {
    fn from(kind: MessageErrorKind) -> Self {
        match kind.is_unsupported() {
            true => Self::Unsupported,
            false => Self::Malformed,
        }
    }
}

impl From<OverLimit> for ClosedReason {
    fn from(over: OverLimit) -> Self {
        match over {
            OverLimit::Values => Self::SourceTooHeavy,
            OverLimit::Bytes => Self::SourceMemoryFull,
            OverLimit::BytesOfNetwork => Self::NetworkMemoryFull,
        }
    }
}

impl From<OverLimit> for SyncRefusalReason {
    fn from(over: OverLimit) -> Self {
        match over {
            OverLimit::Values => Self::SourceTooHeavy,
            OverLimit::Bytes | OverLimit::BytesOfNetwork => Self::SourceMemoryFull,
        }
    }
}

impl From<ChangeResult> for ManagementResult {
    fn from(result: ChangeResult) -> Self {
        match result {
            ChangeResult::Done => Self::Changed,
            ChangeResult::Refused => Self::ChangeRefused,
            ChangeResult::NotSaved => Self::ChangeNotSaved,
            ChangeResult::NotErased => Self::NotErased,
        }
    }
}

impl From<CallRefusal> for ManagementResult {
    fn from(refusal: CallRefusal) -> Self {
        match refusal {
            CallRefusal::ContentType | CallRefusal::BodyLength(_) | CallRefusal::TooLarge => {
                Self::Invalid
            }
            CallRefusal::Unauthorized => Self::Unauthorized,
            CallRefusal::TooManyFailures(_) => Self::TooManyFailures,
        }
    }
}

impl From<EventResult> for EventOutcome {
    fn from(result: EventResult) -> Self {
        match result {
            EventResult::Stored => Self::Stored,
            EventResult::Replaced => Self::Replaced,
            EventResult::Duplicate => Self::Duplicate,
            EventResult::Broadcast => Self::Broadcast,
            EventResult::Refused(_) => Self::Refused,
            EventResult::Failed => Self::Failed,
            EventResult::Joined => Self::Joined,
            EventResult::Left => Self::Left,
        }
    }
}

impl From<&EventRefusal> for RefusalReason {
    fn from(refusal: &EventRefusal) -> Self {
        match refusal {
            EventRefusal::AuthRequired => Self::AuthRequired,
            EventRefusal::TooOld => Self::CreatedAtTooOld,
            EventRefusal::TooNew => Self::CreatedAtTooNew,
            EventRefusal::AuthEvent => Self::AuthEvent,
            EventRefusal::OnlyFromTheRelay => Self::OnlyFromTheRelay,
            EventRefusal::AuthorIsTheRelay => Self::AuthorIsTheRelay,
            EventRefusal::EventBanned => Self::EventBanned,
            EventRefusal::PubkeyBanned => Self::PubkeyBanned,
            EventRefusal::PubkeyNotAllowed => Self::PubkeyNotAllowed,
            EventRefusal::KindNotAllowed => Self::KindNotAllowed,
            EventRefusal::Protected => Self::Protected,
            EventRefusal::ProtectedRepost => Self::ProtectedRepost,
            EventRefusal::AuthorNotAuthenticated => Self::ProtectedAuthRequired,
            EventRefusal::NotTheAuthor => Self::ProtectedNotTheAuthor,
            EventRefusal::AppDataNotAuthenticated => Self::AppDataAuthRequired,
            EventRefusal::ContentTooLong { .. } => Self::ContentTooLong,
            EventRefusal::DataUrl => Self::DataUrl,
            EventRefusal::Expired => Self::Expired,
            EventRefusal::NotForThisRelay => Self::NotForThisRelay,
            EventRefusal::Group(refusal) => (*refusal).into(),
            EventRefusal::GroupNotAuthenticated => Self::GroupAuthRequired,
            EventRefusal::GroupNotTheAuthor => Self::GroupNotTheAuthor,
        }
    }
}

impl From<MalformedRequest> for RefusalReason {
    fn from(error: MalformedRequest) -> Self {
        match error {
            MalformedRequest::WrongTime { .. } => Self::MembershipWrongTime,
            MalformedRequest::NoClaim => Self::MembershipNoClaim,
            MalformedRequest::NotProtected => Self::MembershipNotProtected,
        }
    }
}

impl From<GroupRefusal> for RefusalReason {
    fn from(refusal: GroupRefusal) -> Self {
        match refusal {
            GroupRefusal::MissingTag { .. } => Self::GroupMissingTag,
            GroupRefusal::RepeatedTag { .. } => Self::GroupRepeatedTag,
            GroupRefusal::MalformedTag { .. } => Self::GroupMalformedTag,
            GroupRefusal::LongTag { .. } => Self::GroupLongTag,
            GroupRefusal::InvalidGroupId { .. } => Self::GroupInvalidId,
            GroupRefusal::UnknownGroup => Self::GroupUnknown,
            GroupRefusal::TooOld => Self::GroupEventTooOld,
            GroupRefusal::OlderThanGroup => Self::GroupEventBeforeGroup,
            GroupRefusal::OlderThanDeletion => Self::GroupEventBeforeDelete,
            GroupRefusal::Expiring => Self::GroupExpiringModeration,
            GroupRefusal::UnknownPrevious => Self::GroupUnknownPrevious,
            GroupRefusal::StateEvent => Self::GroupStateEvent,
            GroupRefusal::UnsupportedModeration => Self::GroupUnsupportedAction,
            GroupRefusal::LiveKit => Self::GroupLivekit,
            GroupRefusal::TooMany { .. } => Self::GroupLimit,
            GroupRefusal::MembersOnly => Self::GroupMembersOnly,
            GroupRefusal::UnsupportedKind => Self::GroupUnsupportedKind,
            GroupRefusal::NotAllowed => Self::GroupNotAllowed,
            GroupRefusal::CreationNotAllowed => Self::GroupCreationRefused,
            GroupRefusal::GroupExists => Self::GroupExists,
            GroupRefusal::GroupBeingRemoved => Self::GroupBeingRemoved,
            GroupRefusal::NotAMember => Self::GroupNotAMember,
            GroupRefusal::AlreadyMember => Self::GroupAlreadyMember,
            GroupRefusal::TooFast => Self::GroupTooFast,
            GroupRefusal::Closed => Self::GroupClosed,
            GroupRefusal::LastAdmin => Self::GroupLastAdmin,
            GroupRefusal::UnknownTarget => Self::GroupUnknownTarget,
            GroupRefusal::ModerationTarget => Self::GroupModerationTarget,
            GroupRefusal::InviteExists => Self::GroupInviteExists,
            GroupRefusal::RepeatedPin => Self::GroupRepeatedPin,
            GroupRefusal::UnknownParent => Self::GroupUnknownParent,
            GroupRefusal::NotAdminOfParent => Self::GroupNotAdminOfParent,
            GroupRefusal::Cycle => Self::GroupCycle,
            GroupRefusal::WrongChildren => Self::GroupWrongChildren,
        }
    }
}

impl From<StorageRefusal> for RefusalReason {
    fn from(refusal: StorageRefusal) -> Self {
        match refusal {
            StorageRefusal::WriteCost(_) => Self::WriteRateLimited,
            StorageRefusal::DailyAmount(_) => Self::DailyStorageLimited,
            StorageRefusal::LargeWhileScarce | StorageRefusal::ShareWhileScarce => {
                Self::StorageScarce
            }
        }
    }
}

impl From<VerifyError> for RefusalReason {
    fn from(error: VerifyError) -> Self {
        match error {
            VerifyError::IdMismatch => Self::IdMismatch,
            VerifyError::InvalidPubkey => Self::InvalidPubkey,
            VerifyError::InvalidSignature => Self::InvalidSignature,
        }
    }
}

impl From<VerifyError> for AuthenticationFailure {
    fn from(error: VerifyError) -> Self {
        match error {
            VerifyError::IdMismatch => Self::IdMismatch,
            VerifyError::InvalidPubkey => Self::InvalidPubkey,
            VerifyError::InvalidSignature => Self::InvalidSignature,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    fn names<L: Label>() -> Vec<&'static str> {
        L::ALL.iter().map(|label| label.text()).collect()
    }

    #[test]
    fn ラベルの値は重複せず_引用符もエスケープも要らない文字だけでできている() {
        for names in [
            names::<ConnectionRefusal>(),
            names::<ConnectionEnd>(),
            names::<HttpStatus>(),
            names::<MessageType>(),
            names::<EventOutcome>(),
            names::<RefusalReason>(),
            names::<AuthenticationFailure>(),
            names::<ClosedReason>(),
            names::<SyncRefusalReason>(),
            names::<ManagementResult>(),
            names::<ProfileNotice>(),
            names::<WriteQueueShare>(),
            names::<MemoryUse>(),
        ] {
            assert_eq!(names.iter().collect::<BTreeSet<_>>().len(), names.len());
            for name in names {
                assert!(
                    name.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)),
                    "{name}"
                );
            }
        }
    }

    #[test]
    fn 列挙の順番が_数える場所の番号と一致する() {
        for (index, reason) in RefusalReason::ALL.iter().enumerate() {
            assert_eq!(*reason as usize, index);
        }
        assert_eq!(RefusalReason::COUNT, RefusalReason::ALL.len());
    }

    #[test]
    fn 外部から届いた種別名は_決めた種類のどれかになる() {
        for (label, expected) in [
            (Some("EVENT"), MessageType::Event),
            (Some("AUTH"), MessageType::Auth),
            (Some("NEG-OPEN"), MessageType::NegOpen),
            (Some("event"), MessageType::Unknown),
            (Some("binary"), MessageType::Unknown),
            (Some("NEVER-SEEN"), MessageType::Unknown),
            (None, MessageType::Unknown),
        ] {
            assert_eq!(MessageType::of_unreadable(label), expected, "{label:?}");
        }
    }

    #[test]
    fn 列挙した状態コードは_その番号の名前になり_ほかは_other_にまとめる() {
        for status in 100..600_u16 {
            let name = HttpStatus::from(status).name();
            let is_listed = names::<HttpStatus>().contains(&status.to_string().as_str());
            match is_listed {
                true => assert_eq!(name, status.to_string()),
                false => assert_eq!(name, "other"),
            }
        }
    }
}
