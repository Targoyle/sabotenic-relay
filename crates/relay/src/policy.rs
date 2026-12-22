use sabotenic_proto::{
    ClientMessageError, ErrorReply, Event, EventLimits, Filter, FilterLimits, MessageLimits,
    RequestKind, SubscriptionId,
};

use crate::config::Limits;

pub fn message_limits(limits: &Limits) -> MessageLimits {
    MessageLimits {
        max_bytes: limits.max_message_bytes,
        max_filters: limits.max_filters,
        max_total_values: limits.max_filter_values_per_request,
        event: EventLimits {
            max_bytes: limits.max_message_bytes,
            max_tags: limits.max_event_tags,
            ..EventLimits::default()
        },
        filter: FilterLimits {
            max_values: limits.max_filter_values,
        },
    }
}

pub fn refuse_event(limits: &Limits, event: &Event, now: u64) -> Option<&'static str> {
    let past = limits.created_at_past_secs;
    let future = limits.created_at_future_secs;
    if past != 0 && event.created_at < now.saturating_sub(past) {
        return Some("invalid: event creation date is too far in the past");
    }
    if future != 0 && event.created_at > now.saturating_add(future) {
        return Some("invalid: event creation date is too far in the future");
    }
    if event.expiration().is_some_and(|at| at <= now) {
        return Some("invalid: event has expired");
    }
    None
}

pub fn refuse_subscription_id(limits: &Limits, id: &SubscriptionId) -> Option<String> {
    let max = limits.max_subid_length;
    (id.as_str().chars().count() > max)
        .then(|| format!("invalid: subscription id is longer than {max} characters"))
}

pub fn clamp_limits(limits: &Limits, filters: &mut [Filter]) {
    for filter in filters {
        let asked = filter.limit.unwrap_or(limits.default_limit);
        filter.limit = Some(asked.min(limits.max_limit));
    }
}

pub fn subscription_ended_by(error: &ClientMessageError) -> Option<&str> {
    match &error.reply {
        ErrorReply::Closed {
            request: RequestKind::Req,
            subscription_id,
        } => Some(subscription_id),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use sabotenic_proto::signing::SigningKey;
    use sabotenic_proto::{ClientMessage, Request};

    use super::*;

    const NOW: u64 = 1_700_000_000;

    fn event_at(created_at: u64, tags: Vec<Vec<String>>) -> Event {
        SigningKey::from_seed(1).sign_event(created_at, 1, tags, "")
    }

    fn request(message: &str) -> Request {
        match ClientMessage::parse_str(message, &message_limits(&Limits::default())) {
            Ok(ClientMessage::Req(request)) => request,
            other => panic!("REQ として読めるはず: {other:?}"),
        }
    }

    #[test]
    fn 作成時刻の範囲を確認する() {
        let limits = Limits {
            created_at_past_secs: 100,
            created_at_future_secs: 10,
            ..Limits::default()
        };
        let refused = |created_at| refuse_event(&limits, &event_at(created_at, vec![]), NOW);
        assert!(refused(NOW - 101).is_some());
        assert!(refused(NOW - 100).is_none());
        assert!(refused(NOW + 10).is_none());
        assert!(refused(NOW + 11).is_some());
        assert!(refused(u64::MAX).is_some());
        assert!(refuse_event(&Limits::default(), &event_at(0, vec![]), NOW).is_none());
    }

    #[test]
    fn 期限を過ぎたイベントを断る() {
        let refused = |at: u64| {
            let tags = vec![vec!["expiration".to_owned(), at.to_string()]];
            refuse_event(&Limits::default(), &event_at(NOW, tags), NOW).is_some()
        };
        assert!(refused(NOW - 1));
        assert!(refused(NOW));
        assert!(!refused(NOW + 1));
    }

    #[test]
    fn 設定より長い購読_id_を断る() {
        let limits = Limits {
            max_subid_length: 3,
            ..Limits::default()
        };
        let refused = |id| refuse_subscription_id(&limits, &SubscriptionId::new(id).unwrap());
        assert!(refused("日本語").is_none());
        assert!(refused("abcd").is_some());
    }

    #[test]
    fn 件数の上限を当てはめる() {
        let limits = Limits {
            max_limit: 50,
            default_limit: 20,
            ..Limits::default()
        };
        let mut filters =
            request(r#"["REQ","a",{},{"limit":0},{"limit":30},{"limit":51}]"#).filters;
        clamp_limits(&limits, &mut filters);
        let clamped: Vec<_> = filters.iter().map(|filter| filter.limit).collect();
        assert_eq!(clamped, [Some(20), Some(0), Some(30), Some(50)]);
    }

    #[test]
    fn 解析に失敗した_req_だけが_購読を終わらせる() {
        let ended = |message: &str| {
            let error = ClientMessage::parse_str(message, &message_limits(&Limits::default()))
                .expect_err("解析に失敗するはず");
            subscription_ended_by(&error).map(str::to_owned)
        };
        assert_eq!(ended(r#"["REQ","s",{"limit":-1}]"#).as_deref(), Some("s"));
        assert_eq!(ended(r#"["REQ","s",{"search":"x"}]"#).as_deref(), Some("s"));
        assert_eq!(ended(r#"["COUNT","s",{"limit":-1}]"#), None);
        assert_eq!(ended(r#"["CLOSE","s","x"]"#), None);
    }
}
