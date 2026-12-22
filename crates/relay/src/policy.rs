use sabotenic_proto::{
    ClientMessageError, ErrorReply, Event, EventLimits, Filter, FilterLimits, MessageLimits,
    Request, SubscriptionId, VerifyError, hex,
};

use crate::config::Limits;

pub fn message_limits(limits: &Limits) -> MessageLimits {
    MessageLimits {
        max_bytes: limits.max_message_bytes,
        max_filters: limits.max_filters,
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

pub fn write_json_if_id_matches(event: &Event, out: &mut Vec<u8>) -> Result<(), VerifyError> {
    if event.write_json_and_compute_id(out) == event.id {
        Ok(())
    } else {
        Err(VerifyError::IdMismatch)
    }
}

pub fn verify_signature_after_id(event: &Event) -> Result<(), VerifyError> {
    event.verify_signature()
}

pub fn refuse_request(limits: &Limits, request: &Request) -> Option<String> {
    if request.id.as_str().chars().count() > limits.max_subid_length {
        return Some(format!(
            "invalid: subscription id is longer than {} characters",
            limits.max_subid_length
        ));
    }
    if request.has_search {
        return Some("unsupported: search is not supported".to_owned());
    }
    let malformed = request
        .filters
        .iter()
        .flat_map(|filter| &filter.tags)
        .find(|tag| {
            matches!(tag.name, b'e' | b'p')
                && !tag
                    .values
                    .iter()
                    .all(|value| hex::decode::<32>(value).is_some())
        })?;
    Some(format!(
        "invalid: `#{}` values must be 64 lowercase hex characters",
        char::from(malformed.name)
    ))
}

pub fn clamp_limits(limits: &Limits, filters: &mut [Filter]) {
    for filter in filters {
        let asked = filter.limit.unwrap_or(limits.default_limit);
        filter.limit = Some(asked.min(limits.max_limit));
    }
}

pub fn count_values(filters: &[Filter]) -> usize {
    filters
        .iter()
        .map(|filter| {
            filter.ids.as_ref().map_or(0, Vec::len)
                + filter.authors.as_ref().map_or(0, Vec::len)
                + filter.kinds.as_ref().map_or(0, Vec::len)
                + filter
                    .tags
                    .iter()
                    .map(|tag| tag.values.len())
                    .sum::<usize>()
        })
        .sum()
}

pub fn subscription_ended_by<'e>(
    error: &'e ClientMessageError,
    message: &str,
) -> Option<&'e SubscriptionId> {
    match &error.reply {
        ErrorReply::Closed(id) if is_req(message) => Some(id),
        _ => None,
    }
}

fn is_req(message: &str) -> bool {
    const WHITESPACE: [char; 4] = [' ', '\t', '\n', '\r'];
    message
        .trim_start_matches(WHITESPACE)
        .strip_prefix('[')
        .is_some_and(|rest| rest.trim_start_matches(WHITESPACE).starts_with("\"REQ\""))
}

#[cfg(test)]
mod tests {
    use sabotenic_proto::ClientMessage;
    use sabotenic_proto::signing::SigningKey;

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
    fn 中身と合わない_id_を断る() {
        let mut event = event_at(NOW, vec![]);
        let mut json = Vec::new();
        assert_eq!(write_json_if_id_matches(&event, &mut json), Ok(()));
        assert!(!json.is_empty());
        event.content.push('x');
        assert_eq!(
            write_json_if_id_matches(&event, &mut Vec::new()),
            Err(VerifyError::IdMismatch)
        );
    }

    #[test]
    fn 形式の違うタグの値と検索を断る() {
        let limits = Limits::default();
        let refused = |filter: &str| {
            refuse_request(&limits, &request(&format!("[\"REQ\",\"a\",{filter}]"))).is_some()
        };
        assert!(refused(r##"{"#e":["abc"]}"##));
        assert!(refused(&format!(r##"{{"#p":["{}"]}}"##, "A".repeat(64))));
        assert!(refused(r#"{"search":"x"}"#));
        assert!(!refused(&format!(r##"{{"#p":["{}"]}}"##, "a".repeat(64))));
        assert!(!refused(r##"{"#t":["abc"],"#e":[]}"##));
    }

    #[test]
    fn 設定より長い購読_id_を断る() {
        let limits = Limits {
            max_subid_length: 3,
            ..Limits::default()
        };
        assert!(refuse_request(&limits, &request(r#"["REQ","日本語",{}]"#)).is_none());
        assert!(refuse_request(&limits, &request(r#"["REQ","abcd",{}]"#)).is_some());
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
    fn 値の総数を数える() {
        let filters = request(r##"["REQ","a",{"kinds":[1,2],"#t":["x","y","z"]},{"kinds":[1]}]"##);
        assert_eq!(count_values(&filters.filters), 6);
    }

    #[test]
    fn 解析に失敗した_req_だけが_購読を終わらせる() {
        let ended = |message: &str| {
            let error = ClientMessage::parse_str(message, &message_limits(&Limits::default()))
                .expect_err("解析に失敗するはず");
            subscription_ended_by(&error, message).map(|id| id.as_str().to_owned())
        };
        assert_eq!(ended(r#"["REQ","s",{"limit":-1}]"#).as_deref(), Some("s"));
        assert_eq!(
            ended(" [ \"REQ\" , \"s\",{\"limit\":-1}]").as_deref(),
            Some("s")
        );
        assert_eq!(ended(r#"["COUNT","s",{"limit":-1}]"#), None);
        assert_eq!(ended(r#"["CLOSE","s","x"]"#), None);
    }
}
