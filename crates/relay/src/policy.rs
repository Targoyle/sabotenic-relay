use sabotenic_proto::{
    ErrorReply, Event, EventLimits, Filter, FilterLimits, KIND_AUTHENTICATION, KIND_GENERIC_REPOST,
    KIND_REPOST, MessageLimits, Pubkey, RequestKind, SubscriptionId, embeds_protected_event,
};
use sabotenic_store::{Count, Query, Viewer, Visibility};
use sabotenic_subs::count_values;

use crate::config::{Config, Limits, Nips};
use crate::data_url::contains_base64_data_url;
use crate::membership::is_published_only_by_the_relay;
use crate::moderation::Moderation;
use crate::read_rules::APP_DATA;
use crate::refused_events::EventRefusal;
use crate::session::Denial;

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
        max_sync_message_bytes: config.sync.max_request_bytes,
        event: EventLimits {
            max_bytes: limits.max_message_bytes,
            max_tags: limits.max_event_tags,
            ..EventLimits::default()
        },
        filter: FilterLimits {
            max_values: limits.max_filter_values,
            max_search_bytes: config.nips.nip50.then_some(config.search.max_query_bytes),
        },
    }
}

pub fn refuse_event(
    limits: &Limits,
    nips: &Nips,
    moderation: &Moderation,
    authenticated: &[Pubkey],
    event: &Event,
    now: u64,
) -> Option<EventRefusal> {
    let past = limits.created_at_past_secs;
    let future = limits.created_at_future_secs;
    if past != 0 && event.created_at < now.saturating_sub(past) {
        return Some(EventRefusal::TooOld);
    }
    if future != 0 && event.created_at > now.saturating_add(future) {
        return Some(EventRefusal::TooNew);
    }
    if event.kind == KIND_AUTHENTICATION {
        return Some(EventRefusal::AuthEvent);
    }
    if nips.nip43 && is_published_only_by_the_relay(event.kind) {
        return Some(EventRefusal::OnlyFromTheRelay);
    }
    if let Some(refusal) = moderation.refuse(&limits.allowed_kinds, event) {
        return Some(refusal);
    }
    if let Some(refusal) = refuse_protected(nips, authenticated, event) {
        return Some(refusal);
    }
    if nips.nip78 && authenticated.is_empty() && APP_DATA.contains(&event.kind) {
        return Some(EventRefusal::AppDataNotAuthenticated);
    }
    if let Some(refusal) = refuse_long_content(limits, event) {
        return Some(refusal);
    }
    if matches!(event.kind, KIND_REPOST | KIND_GENERIC_REPOST)
        && embeds_protected_event(&event.content)
    {
        return Some(EventRefusal::ProtectedRepost);
    }
    if limits.refuse_data_urls && has_base64_data_url(event) {
        return Some(EventRefusal::DataUrl);
    }
    if nips.nip40 && event.expiration().is_some_and(|at| at <= now) {
        return Some(EventRefusal::Expired);
    }
    None
}

pub fn refuse_protected(
    nips: &Nips,
    authenticated: &[Pubkey],
    event: &Event,
) -> Option<EventRefusal> {
    if !event.is_protected() {
        return None;
    }
    if !nips.nip70 || !nips.nip42 {
        return Some(EventRefusal::Protected);
    }
    if authenticated.contains(&event.pubkey) {
        return None;
    }
    Some(match Denial::of(authenticated) {
        Denial::AuthRequired => EventRefusal::AuthorNotAuthenticated,
        Denial::Restricted => EventRefusal::NotTheAuthor,
    })
}

fn refuse_long_content(limits: &Limits, event: &Event) -> Option<EventRefusal> {
    let max_characters = limits.max_content_length_of(event.kind)?;
    if event.content.len() <= max_characters {
        return None;
    }
    let characters = event.content.chars().count();
    (characters > max_characters).then_some(EventRefusal::ContentTooLong {
        characters,
        max_characters,
    })
}

fn has_base64_data_url(event: &Event) -> bool {
    std::iter::once(&event.content)
        .chain(event.tags.iter().flatten())
        .any(|text| contains_base64_data_url(text))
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

pub fn asks_only_for_hidden_events(viewer: &Viewer, filters: &[Filter]) -> bool {
    let is_hidden = |filter| viewer.visibility_of(filter) == Visibility::Hidden;
    !filters.is_empty() && filters.iter().all(is_hidden)
}

pub fn searches_only_new_events(filter: &Filter) -> bool {
    filter.search.is_some() && filter.limit == Some(0)
}

pub fn clamp_limits(limits: &Limits, filters: &mut [Filter]) {
    for filter in filters {
        let asked = filter.limit.unwrap_or(limits.default_limit);
        filter.limit = Some(asked.min(limits.max_limit));
    }
}

pub fn reply_over_rate(reply: &ErrorReply) -> &ErrorReply {
    let has_id_to_echo = match reply {
        ErrorReply::Notice => false,
        ErrorReply::Ok(_) => true,
        ErrorReply::Closed {
            subscription_id, ..
        }
        | ErrorReply::NegErr { subscription_id } => SubscriptionId::new(subscription_id).is_ok(),
    };
    match has_id_to_echo {
        true => reply,
        false => &ErrorReply::Notice,
    }
}

pub fn subscription_ended_by(reply: &ErrorReply) -> Option<&str> {
    match reply {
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
    use sabotenic_proto::{ClientMessage, Request, hex};

    use super::*;
    use crate::read_rules::read_rules;

    const NOW: u64 = 1_700_000_000;

    fn refuse_event(limits: &Limits, event: &Event, now: u64) -> Option<EventRefusal> {
        let moderation = Moderation::open(&Config::default(), None).unwrap();
        super::refuse_event(limits, &Nips::default(), &moderation, &[], event, now)
    }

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
    fn 期限切れのイベントを拒否する() {
        let refused = |at: u64| {
            let tags = vec![vec!["expiration".to_owned(), at.to_string()]];
            refuse_event(&Limits::default(), &event_at(NOW, tags), NOW).is_some()
        };
        assert!(refused(NOW - 1));
        assert!(refused(NOW));
        assert!(!refused(NOW + 1));
    }

    #[test]
    fn 期限の対応を無効にすれば_期限切れのイベントも拒否しない() {
        let nips = Nips {
            nip40: false,
            ..Nips::default()
        };
        let expired = event_at(NOW, vec![vec!["expiration".to_owned(), "1".to_owned()]]);
        let moderation = Moderation::open(&Config::default(), None).unwrap();
        let refusal = |nips: &Nips| {
            super::refuse_event(&Limits::default(), nips, &moderation, &[], &expired, NOW)
        };
        assert_eq!(refusal(&Nips::default()), Some(EventRefusal::Expired));
        assert_eq!(refusal(&nips), None);
    }

    #[test]
    fn 許可する_kind_を指定時は一覧外の_kind_を拒否する() {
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
            assert_eq!(refusal(&[3], kind), Some(EventRefusal::KindNotAllowed));
        }
    }

    #[test]
    fn 保護されたイベントを拒否し_kind_検証を先に行う() {
        let protected = event_at(NOW, vec![vec!["-".to_owned()]]);
        let refusal = |allowed_kinds: &[u16]| {
            let limits = Limits {
                allowed_kinds: allowed_kinds.to_vec(),
                ..Limits::default()
            };
            refuse_event(&limits, &protected, NOW).unwrap()
        };
        for allowed_kinds in [&[][..], &[1]] {
            assert_eq!(refusal(allowed_kinds), EventRefusal::Protected);
        }
        assert_eq!(refusal(&[0]), EventRefusal::KindNotAllowed);
    }

    #[test]
    fn 保護されたイベントを埋め込んだリポストだけを_nip_70_の有効無効によらず拒否する() {
        let without_nip70 = Nips {
            nip70: false,
            ..Nips::default()
        };
        let embed = |tags| {
            let mut json = Vec::new();
            event_at(NOW, tags).write_json(&mut json);
            String::from_utf8(json).unwrap()
        };
        let moderation = Moderation::open(&Config::default(), None).unwrap();
        let protected = embed(vec![vec!["-".to_owned()]]);
        let unprotected = embed(vec![vec!["t".to_owned(), "-".to_owned()]]);
        for nips in [Nips::default(), without_nip70] {
            let refusal = |kind, content: &str| {
                let event = SigningKey::from_seed(2).sign_event(NOW, kind, vec![], content);
                super::refuse_event(
                    &Limits::default(),
                    &nips,
                    &moderation,
                    &[event.pubkey],
                    &event,
                    NOW,
                )
            };
            for kind in [6, 16] {
                let refused = refusal(kind, &protected);
                assert_eq!(refused, Some(EventRefusal::ProtectedRepost), "{kind}");
                for content in ["", &unprotected, "JSON ではない本文"] {
                    assert_eq!(refusal(kind, content), None, "{kind} {content}");
                }
            }
            for kind in [1, 7, 30023] {
                assert_eq!(refusal(kind, &protected), None, "{kind}");
            }
        }
    }

    #[test]
    fn 保護されたイベントは_nip_42_と_nip_70_が有効なら_認証済みの本人からだけ受け付ける() {
        let moderation = Moderation::open(&Config::default(), None).unwrap();
        let protected = event_at(NOW, vec![vec!["-".to_owned()]]);
        let [author, other] = [1, 2].map(|seed| SigningKey::from_seed(seed).pubkey());
        let refusal = |nip42: bool, nip70: bool, authenticated: &[Pubkey]| {
            let nips = Nips {
                nip42,
                nip70,
                ..Nips::default()
            };
            super::refuse_event(
                &Limits::default(),
                &nips,
                &moderation,
                authenticated,
                &protected,
                NOW,
            )
        };
        for (authenticated, expected) in [
            (&[][..], Some(EventRefusal::AuthorNotAuthenticated)),
            (&[other], Some(EventRefusal::NotTheAuthor)),
            (&[author], None),
            (&[other, author], None),
        ] {
            assert_eq!(refusal(true, true, authenticated), expected);
            for (nip42, nip70) in [(false, true), (true, false), (false, false)] {
                assert_eq!(
                    refusal(nip42, nip70, authenticated),
                    Some(EventRefusal::Protected)
                );
            }
        }
    }

    #[test]
    fn アプリのデータは_nip_78_が有効なら_認証していない接続からは受け付けない() {
        let [author, other] = [1, 2].map(|seed| SigningKey::from_seed(seed).pubkey());
        let moderation = Moderation::open(&Config::default(), None).unwrap();
        let refusal = |nip78: bool, kind: u16, authenticated: &[Pubkey]| {
            let nips = Nips {
                nip42: true,
                nip78,
                ..Nips::default()
            };
            let event = SigningKey::from_seed(1).sign_event(NOW, kind, vec![], "");
            super::refuse_event(
                &Limits::default(),
                &nips,
                &moderation,
                authenticated,
                &event,
                NOW,
            )
        };
        for kind in [78, 30078] {
            assert_eq!(
                refusal(true, kind, &[]),
                Some(EventRefusal::AppDataNotAuthenticated)
            );
            assert_eq!(refusal(true, kind, &[author]), None);
            assert_eq!(refusal(true, kind, &[other]), None);
            assert_eq!(refusal(false, kind, &[]), None);
        }
        for kind in [1, 4, 1059, 31234] {
            assert_eq!(refusal(true, kind, &[]), None);
        }
    }

    #[test]
    fn すべてのフィルターが読めないイベントだけを求めているかを判定する() {
        let nips = Nips {
            nip59: true,
            nip78: true,
            ..Nips::default()
        };
        let [own, other] = [1, 2].map(|seed| SigningKey::from_seed(seed).pubkey());
        let anonymous = Viewer::new(read_rules(&nips), &[]);
        let viewer = Viewer::new(read_rules(&nips), &[own]);
        let by_other = format!(r#"{{"kinds":[78],"authors":["{}"]}}"#, hex::encode(&other));
        for (filters, for_anonymous, for_viewer) in [
            (r#"{"kinds":[1059]}"#, true, false),
            (r#"{"kinds":[1059]},{"kinds":[78,30078]}"#, true, false),
            (r#"{"kinds":[1059]},{"kinds":[1]}"#, false, false),
            (r#"{"kinds":[1,1059]}"#, false, false),
            (r#"{}"#, false, false),
            (&by_other, true, true),
        ] {
            let filters = request(&format!(r#"["REQ","s",{filters}]"#)).filters;
            let asks = |viewer| asks_only_for_hidden_events(viewer, &filters);
            assert_eq!(asks(&anonymous), for_anonymous, "{filters:?}");
            assert_eq!(asks(&viewer), for_viewer, "{filters:?}");
            assert!(!asks(&Viewer::default()));
        }
        assert!(!asks_only_for_hidden_events(&anonymous, &[]));
    }

    #[test]
    fn 認証イベントは_許可する_kind_に含めても_認証の有効無効によらず拒否する() {
        let moderation = Moderation::open(&Config::default(), None).unwrap();
        let event = SigningKey::from_seed(1).sign_event(NOW, KIND_AUTHENTICATION, vec![], "");
        for nip42 in [true, false] {
            for allowed_kinds in [vec![], vec![1], vec![KIND_AUTHENTICATION]] {
                let limits = Limits {
                    allowed_kinds,
                    ..Limits::default()
                };
                let nips = Nips {
                    nip42,
                    ..Nips::default()
                };
                assert_eq!(
                    super::refuse_event(&limits, &nips, &moderation, &[event.pubkey], &event, NOW),
                    Some(EventRefusal::AuthEvent)
                );
            }
        }
    }

    #[test]
    fn 本文長を文字数で比較し_上限超過時は拒否する() {
        const MAX: usize = 4;
        let limits = Limits {
            max_content_length: MAX,
            ..Limits::default()
        };
        let characters_refused = |limits: &Limits, content: &str| {
            let event = SigningKey::from_seed(1).sign_event(NOW, 1, vec![], content);
            refuse_event(limits, &event, NOW).map(|refusal| match refusal {
                EventRefusal::ContentTooLong {
                    characters,
                    max_characters: MAX,
                } => characters,
                other => panic!("本文長で拒否するはず: {other:?}"),
            })
        };
        for content in ["", "abcd", "日本語だ", "🌵🌵🌵🌵", "👨‍👩", "e\u{301}e\u{301}"]
        {
            assert_eq!(characters_refused(&limits, content), None, "{content}");
        }
        for (content, characters) in [
            ("abcde", 5),
            ("日本語です", 5),
            ("🌵🌵🌵🌵🌵", 5),
            ("👨‍👩‍👧", 5),
            ("a\n\n\n\n\n", 6),
        ] {
            assert_eq!(
                characters_refused(&limits, content),
                Some(characters),
                "{content}"
            );
        }
        assert_eq!(
            characters_refused(&Limits::default(), &"長".repeat(40_000)),
            None
        );
    }

    #[test]
    fn 本文長は_kind_別設定を優先し_リポストも同じルールで数える() {
        let limits = Limits {
            max_content_length: 10,
            max_content_length_by_kind: [(1, 5), (6, 20), (30023, 0)].into(),
            ..Limits::default()
        };
        let is_refused = |kind: u16, characters: usize| {
            let content = "x".repeat(characters);
            let event = SigningKey::from_seed(1).sign_event(NOW, kind, vec![], content);
            refuse_event(&limits, &event, NOW).is_some()
        };
        for (kind, max) in [(1, 5), (6, 20), (16, 10), (0, 10), (20001, 10)] {
            assert!(!is_refused(kind, max), "{kind}");
            assert!(is_refused(kind, max + 1), "{kind}");
        }
        assert!(!is_refused(30023, 100_000));
    }

    #[test]
    fn data_url_は本文とタグのいずれかにあれば設定有効時のみ拒否する() {
        let limits = Limits {
            refuse_data_urls: true,
            ..Limits::default()
        };
        let url = |payload: usize| format!("data:image/png;base64,{}", "A".repeat(payload));
        let events = |url: &str| {
            let sign = |tags: Vec<Vec<String>>, content: String| {
                SigningKey::from_seed(1).sign_event(NOW, 1, tags, content)
            };
            let tag = |elements: &[&str]| elements.iter().map(|&e| e.to_owned()).collect();
            [
                sign(vec![], format!("画像です {url} どうぞ")),
                sign(vec![tag(&["t", "x"]), tag(&["image", url])], String::new()),
                sign(vec![tag(&[url])], String::new()),
                sign(
                    vec![tag(&["imeta", "m image/png", &format!("url {url}")])],
                    String::new(),
                ),
            ]
        };
        for event in events(&url(64)) {
            assert_eq!(
                refuse_event(&limits, &event, NOW),
                Some(EventRefusal::DataUrl)
            );
            assert_eq!(refuse_event(&Limits::default(), &event, NOW), None);
        }
        for event in events(&url(63)) {
            assert_eq!(refuse_event(&limits, &event, NOW), None);
        }
    }

    #[test]
    fn 時刻_kind_保護_長さ_data_url_期限の順に確認する() {
        let tags = ["-", "expiration"].map(|name| vec![name.to_owned(), "1".to_owned()]);
        let content = format!("data:;base64,{}", "A".repeat(64));
        let mut event = SigningKey::from_seed(1).sign_event(NOW + 11, 1, tags.into(), content);
        let mut limits = Limits {
            created_at_future_secs: 10,
            allowed_kinds: vec![0],
            max_content_length: 10,
            refuse_data_urls: true,
            ..Limits::default()
        };
        let refusal = |limits: &Limits, event: &Event| refuse_event(limits, event, NOW);
        assert_eq!(refusal(&limits, &event), Some(EventRefusal::TooNew));
        event.created_at = NOW;
        assert_eq!(refusal(&limits, &event), Some(EventRefusal::KindNotAllowed));
        limits.allowed_kinds.clear();
        assert_eq!(refusal(&limits, &event), Some(EventRefusal::Protected));
        event.tags.remove(0);
        assert_eq!(
            refusal(&limits, &event),
            Some(EventRefusal::ContentTooLong {
                characters: 77,
                max_characters: 10
            })
        );
        limits.max_content_length = 0;
        assert_eq!(refusal(&limits, &event), Some(EventRefusal::DataUrl));
        event.content.clear();
        assert_eq!(refusal(&limits, &event), Some(EventRefusal::Expired));
        event.tags.clear();
        assert_eq!(refusal(&limits, &event), None);
    }

    #[test]
    fn 上限より長い購読_id_を拒否する() {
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

    fn reply_to_unreadable(message: &str) -> ErrorReply {
        ClientMessage::parse_str(message, &message_limits(&Config::default()))
            .expect_err("解析に失敗するはず")
            .reply
    }

    #[test]
    fn レート制限の超過時は_規定の長さの購読_id_かイベントの_id_を読めたときだけ_その_id_で答える()
    {
        let written = |reply: &ErrorReply| {
            let mut out = Vec::new();
            reply.write_to("rate-limited: too many requests", Some("1000"), &mut out);
            out.len()
        };
        let longest = "あ".repeat(64);
        let id = "ab".repeat(32);
        for message in [
            r#"["REQ","s",{"limit":-1}]"#.to_owned(),
            r#"["COUNT","s"]"#.to_owned(),
            format!(r#"["REQ","{longest}",{{"limit":-1}}]"#),
            format!(r#"["EVENT",{{"id":"{id}"}}]"#),
            format!(r#"["AUTH",{{"id":"{id}"}}]"#),
            r#"["NEG-OPEN","s",{"limit":-1},"61"]"#.to_owned(),
            r#"["NEG-MSG","s","zz"]"#.to_owned(),
        ] {
            let reply = reply_to_unreadable(&message);
            assert_ne!(reply, ErrorReply::Notice, "{message}");
            assert_eq!(reply_over_rate(&reply), &reply, "{message}");
            assert!(written(&reply) <= message.len() + 48, "{message}");
        }
        for message in [
            "x".to_owned(),
            r#"["EVENT",{}]"#.to_owned(),
            r#"["REQ",1,{}]"#.to_owned(),
            r#"["REQ","",{}]"#.to_owned(),
            r#"["CLOSE","s","x"]"#.to_owned(),
            format!(r#"["REQ","{longest}x",{{}}]"#),
            format!(r#"["COUNT","{}",{{}}]"#, "x".repeat(10_000)),
            format!(r#"["NEG-MSG","{longest}x","zz"]"#),
        ] {
            let reply = reply_to_unreadable(&message);
            assert_eq!(reply_over_rate(&reply), &ErrorReply::Notice, "{message}");
        }
    }

    #[test]
    fn 解析に失敗した_req_だけが_購読を終わらせる() {
        let ended =
            |message: &str| subscription_ended_by(&reply_to_unreadable(message)).map(str::to_owned);
        assert_eq!(ended(r#"["REQ","s",{"limit":-1}]"#).as_deref(), Some("s"));
        assert_eq!(ended(r#"["REQ","s",{"search":"x"}]"#).as_deref(), Some("s"));
        assert_eq!(ended(r#"["COUNT","s",{"limit":-1}]"#), None);
        assert_eq!(ended(r#"["CLOSE","s","x"]"#), None);
        assert_eq!(ended(r#"["NEG-OPEN","s",{"limit":-1},"61"]"#), None);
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
