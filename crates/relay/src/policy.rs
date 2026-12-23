use sabotenic_proto::{
    ClientMessageError, ErrorReply, Event, EventLimits, Filter, FilterLimits, MessageLimits,
    RequestKind, SubscriptionId,
};
use sabotenic_store::{Count, Query};
use sabotenic_subs::count_values;

use crate::config::{Config, Limits};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Weight {
    pub values: usize,
    pub sources: usize,
}

impl Weight {
    pub fn of_req(filters: &[Filter]) -> Self {
        Self::new(filters, Query::sources_needed)
    }

    pub fn of_count(filters: &[Filter]) -> Self {
        Self::new(filters, Count::sources_needed)
    }

    fn new(filters: &[Filter], sources_needed: impl Fn(&[Filter]) -> usize) -> Self {
        Self {
            values: count_values(filters),
            sources: filters
                .chunks(1)
                .map(sources_needed)
                .max()
                .unwrap_or_default(),
        }
    }

    pub fn while_running(self) -> usize {
        self.values.max(self.sources)
    }

    pub fn after_running(self) -> usize {
        self.values
    }
}

pub fn message_limits(config: &Config) -> MessageLimits {
    let limits = &config.limits;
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
            max_search_bytes: (config.search.enabled).then_some(config.search.max_query_bytes),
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
    if !limits.allowed_kinds.is_empty() && !limits.allowed_kinds.contains(&event.kind) {
        return Some("blocked: this relay does not accept events of this kind");
    }
    if event.is_protected() {
        return Some("blocked: this relay does not accept protected events");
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

pub fn refuse_heavy_request(limits: &Limits, weight: Weight) -> Option<String> {
    let max = limits.max_filter_values_per_request;
    (weight.while_running() > max).then(|| {
        format!(
            "error: the request has too many filter values or author and kind pairs (at most {max})"
        )
    })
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
        match ClientMessage::parse_str(message, &message_limits(&Config::default())) {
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
    fn 許可する_kind_を決めたら_一覧に無い_kind_を断る() {
        let refusal = |allowed_kinds: &[u16], kind: u16| {
            let limits = Limits {
                allowed_kinds: allowed_kinds.to_vec(),
                ..Limits::default()
            };
            let event = SigningKey::from_seed(1).sign_event(NOW, kind, vec![], "");
            refuse_event(&limits, &event, NOW)
        };
        for kind in [0, 1, 5, 7, 20001, 30023, u16::MAX] {
            assert_eq!(refusal(&[], kind), None, "{kind}");
            assert_eq!(refusal(&[u16::MAX, 30023, 20001, 7, 5, 1, 0], kind), None);
            let reason = refusal(&[3], kind).unwrap();
            assert!(reason.starts_with("blocked: "), "{reason}");
        }
    }

    #[test]
    fn 保護されたイベントを断り_kind_の確認を先にする() {
        let protected = event_at(NOW, vec![vec!["-".to_owned()]]);
        let refusal = |allowed_kinds: &[u16]| {
            let limits = Limits {
                allowed_kinds: allowed_kinds.to_vec(),
                ..Limits::default()
            };
            refuse_event(&limits, &protected, NOW).unwrap()
        };
        for allowed_kinds in [&[][..], &[1]] {
            assert_eq!(
                refusal(allowed_kinds),
                "blocked: this relay does not accept protected events"
            );
        }
        assert_eq!(
            refusal(&[0]),
            "blocked: this relay does not accept events of this kind"
        );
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
            let error = ClientMessage::parse_str(message, &message_limits(&Config::default()))
                .expect_err("解析に失敗するはず");
            subscription_ended_by(&error).map(str::to_owned)
        };
        assert_eq!(ended(r#"["REQ","s",{"limit":-1}]"#).as_deref(), Some("s"));
        assert_eq!(ended(r#"["REQ","s",{"search":"x"}]"#).as_deref(), Some("s"));
        assert_eq!(ended(r#"["COUNT","s",{"limit":-1}]"#), None);
        assert_eq!(ended(r#"["CLOSE","s","x"]"#), None);
    }

    #[test]
    fn 要求の数え方は_値の総数と_フィルター_1_つがたどる範囲の数の_大きいほう() {
        let weight = |authors: u8, kinds: u16, filters: usize| {
            let filter = Filter {
                authors: Some((0..authors).map(|i| [i; 32]).collect()),
                kinds: Some((0..kinds).collect()),
                ..Filter::default()
            };
            Weight::of_req(&vec![filter; filters])
        };
        let of_pairs = weight(64, 64, 1);
        assert_eq!(of_pairs.while_running(), 4096);
        assert_eq!(of_pairs.after_running(), 128);
        assert_eq!(weight(64, 64, 10).while_running(), 4096);
        assert_eq!(weight(200, 5, 10).while_running(), 2050);
        assert_eq!(weight(65, 64, 1).while_running(), 129);
        assert_eq!(Weight::of_req(&[]).while_running(), 0);
    }

    #[test]
    fn 何も返さない_limit_0_の_req_は_範囲を数えない() {
        let filters = request(r#"["REQ","a",{"kinds":[1,2,3],"limit":0}]"#).filters;
        assert_eq!(Weight::of_req(&filters).sources, 0);
        assert_eq!(Weight::of_count(&filters).sources, 3);
    }
}
