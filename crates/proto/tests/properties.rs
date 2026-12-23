use std::io;

use proptest::collection::vec;
use proptest::prelude::*;
use sabotenic_proto::{
    ClientMessage, EoseHint, Event, EventError, EventLimits, Filter, FilterError, FilterLimits,
    MessageLimits, RelayMessage, SubscriptionId, TagFilter, hex,
};
use serde::Serialize;
use serde_json::ser::{CharEscape, CompactFormatter, Formatter, Serializer};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

fn text(max: usize) -> impl Strategy<Value = String> {
    let special = prop::sample::select(vec![
        '"',
        '\\',
        '/',
        '\n',
        '\r',
        '\t',
        '\u{8}',
        '\u{c}',
        '\0',
        '\u{1}',
        '\u{b}',
        '\u{1f}',
        '\u{7f}',
        '\u{80}',
        '\u{2028}',
        'あ',
        '🌵',
        '\u{ffff}',
        '\u{10ffff}',
    ]);
    vec(
        prop_oneof![special, any::<char>(), prop::char::range(' ', '~')],
        0..max,
    )
    .prop_map(String::from_iter)
}

prop_compose! {
    fn event()(
        id in any::<[u8; 32]>(),
        pubkey in any::<[u8; 32]>(),
        created_at in prop_oneof![any::<u64>(), 0..2_000_000_000u64],
        kind in any::<u16>(),
        tags in vec(vec(text(12), 1..5), 0..6),
        content in text(80),
        sig in (any::<[u8; 32]>(), any::<[u8; 32]>()),
    ) -> Event {
        let mut both = [0; 64];
        both[..32].copy_from_slice(&sig.0);
        both[32..].copy_from_slice(&sig.1);
        Event { id, pubkey, created_at, kind, tags, content, sig: both }
    }
}

prop_compose! {
    fn filter()(
        ids in prop::option::of(vec(any::<[u8; 32]>(), 0..4)),
        authors in prop::option::of(vec(any::<[u8; 32]>(), 0..4)),
        kinds in prop::option::of(vec(any::<u16>(), 0..6)),
        tags in prop::collection::btree_map("[a-zA-Z]", vec(text(8), 0..4), 0..4),
        since in prop::option::of(any::<u64>()),
        until in prop::option::of(any::<u64>()),
        limit in prop::option::of(any::<u64>()),
    ) -> Filter {
        Filter {
            ids, authors, kinds, since, until, limit,
            search: None,
            tags: tags
                .into_iter()
                .map(|(name, values)| TagFilter {
                    name: name.as_bytes()[0],
                    values: values
                        .into_iter()
                        .map(|value| match name.as_str() {
                            "e" | "p" => hex::encode(&Sha256::digest(value)).into_bytes(),
                            _ => value.into_bytes(),
                        })
                        .collect(),
                })
                .collect(),
        }
    }
}

fn filter_value(filter: &Filter) -> Value {
    let mut map = serde_json::Map::new();
    let hexes = |list: &Vec<[u8; 32]>| list.iter().map(|v| hex::encode(v)).collect::<Vec<_>>();
    if let Some(ids) = &filter.ids {
        map.insert("ids".into(), json!(hexes(ids)));
    }
    if let Some(authors) = &filter.authors {
        map.insert("authors".into(), json!(hexes(authors)));
    }
    if let Some(kinds) = &filter.kinds {
        map.insert("kinds".into(), json!(kinds));
    }
    for (key, value) in [
        ("since", filter.since),
        ("until", filter.until),
        ("limit", filter.limit),
    ] {
        if let Some(value) = value {
            map.insert(key.into(), json!(value));
        }
    }
    for tag in &filter.tags {
        let values: Vec<_> = tag
            .values
            .iter()
            .map(|v| std::str::from_utf8(v).unwrap())
            .collect();
        map.insert(format!("#{}", char::from(tag.name)), json!(values));
    }
    Value::Object(map)
}

fn normalized(filter: &Filter) -> Filter {
    fn list<T: Ord + Clone>(values: &[T]) -> Vec<T> {
        let set: std::collections::BTreeSet<T> = values.iter().cloned().collect();
        set.into_iter().collect()
    }
    let mut tags: Vec<TagFilter> = filter
        .tags
        .iter()
        .map(|tag| TagFilter {
            name: tag.name,
            values: list(&tag.values),
        })
        .collect();
    tags.sort_by_key(|tag| tag.name);
    Filter {
        ids: filter.ids.as_deref().map(list),
        authors: filter.authors.as_deref().map(list),
        kinds: filter.kinds.as_deref().map(list),
        tags,
        search: filter.search.clone(),
        ..*filter
    }
}

fn reference_matches(filter: &Filter, event: &Event) -> bool {
    let has = |list: &Option<Vec<[u8; 32]>>, value| list.as_ref().is_none_or(|l| l.contains(value));
    has(&filter.ids, &event.id)
        && has(&filter.authors, &event.pubkey)
        && filter
            .kinds
            .as_ref()
            .is_none_or(|l| l.contains(&event.kind))
        && filter.since.is_none_or(|since| since <= event.created_at)
        && filter.until.is_none_or(|until| event.created_at <= until)
        && filter.tags.iter().all(|cond| {
            event.tags.iter().any(|tag| {
                tag.len() >= 2
                    && tag[0].as_bytes() == [cond.name]
                    && cond.values.contains(&tag[1].clone().into_bytes())
            })
        })
}

struct VerbatimControls;

impl Formatter for VerbatimControls {
    fn write_char_escape<W: ?Sized + io::Write>(
        &mut self,
        writer: &mut W,
        escape: CharEscape,
    ) -> io::Result<()> {
        match escape {
            CharEscape::AsciiControl(byte) => writer.write_all(&[byte]),
            _ => CompactFormatter.write_char_escape(writer, escape),
        }
    }
}

fn reference_preimage(event: &Event, formatter: impl Formatter) -> Vec<u8> {
    let mut out = Vec::new();
    json!([
        0,
        hex::encode(&event.pubkey),
        event.created_at,
        event.kind,
        event.tags,
        event.content
    ])
    .serialize(&mut Serializer::with_formatter(&mut out, formatter))
    .unwrap();
    out
}

fn reference_parse(json: &[u8]) -> Option<Event> {
    fn bytes<const N: usize>(value: &Value) -> Option<[u8; N]> {
        let text = value.as_str()?;
        let lower = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
        if text.len() != N * 2 || !text.bytes().all(lower) {
            return None;
        }
        let mut out = [0; N];
        for (i, byte) in out.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).ok()?;
        }
        Some(out)
    }
    let value: Value = serde_json::from_slice(json).ok()?;
    let value = value.as_object()?;
    let tags: Vec<Vec<String>> = serde_json::from_value(value.get("tags")?.clone()).ok()?;
    if tags.iter().any(Vec::is_empty) {
        return None;
    }
    Some(Event {
        id: bytes(value.get("id")?)?,
        pubkey: bytes(value.get("pubkey")?)?,
        created_at: value.get("created_at")?.as_u64()?,
        kind: value.get("kind")?.as_u64()?.try_into().ok()?,
        tags,
        content: value.get("content")?.as_str()?.to_owned(),
        sig: bytes(value.get("sig")?)?,
    })
}

fn reference_filter(json: &[u8]) -> Option<Filter> {
    fn list<T>(value: &Value, element: impl Fn(&Value) -> Option<T>) -> Option<Vec<T>> {
        value.as_array()?.iter().map(element).collect()
    }
    let id = |value: &Value| {
        let text = value.as_str()?;
        let id = u128::from_str_radix(text.get(..32)?, 16)
            .ok()?
            .to_be_bytes();
        let rest = u128::from_str_radix(text.get(32..)?, 16)
            .ok()?
            .to_be_bytes();
        let bytes: [u8; 32] = [id, rest].concat().try_into().ok()?;
        (hex::encode(&bytes) == text).then_some(bytes)
    };
    let value: Value = serde_json::from_slice(json).ok()?;
    let mut filter = Filter::default();
    for (key, value) in value.as_object()? {
        match key.as_bytes() {
            b"ids" => filter.ids = Some(list(value, id)?),
            b"authors" => filter.authors = Some(list(value, id)?),
            b"kinds" => filter.kinds = Some(list(value, |v| v.as_u64()?.try_into().ok())?),
            b"since" => filter.since = Some(value.as_u64()?),
            b"until" => filter.until = Some(value.as_u64()?),
            b"limit" => filter.limit = Some(value.as_u64()?),
            [b'#', name] if name.is_ascii_alphabetic() => filter.tags.push(TagFilter {
                name: *name,
                values: list(value, |v| {
                    if matches!(name, b'e' | b'p') {
                        id(v)?;
                    }
                    Some(v.as_str()?.as_bytes().to_vec())
                })?,
            }),
            _ => return None,
        }
    }
    Some(normalized(&filter))
}

fn write(event: &Event) -> Vec<u8> {
    let mut out = Vec::new();
    event.write_json(&mut out);
    out
}

type Edit = (prop::sample::Index, usize, Vec<u8>);

fn mutate(mut bytes: Vec<u8>, edits: &[Edit]) -> Vec<u8> {
    for (at, len, with) in edits {
        let start = at.index(bytes.len() + 1);
        let end = (start + len).min(bytes.len());
        bytes.splice(start..end, with.iter().copied());
    }
    bytes
}

fn edits() -> impl Strategy<Value = Vec<Edit>> {
    let fragment = prop_oneof![
        vec(any::<u8>(), 0..4),
        prop::sample::select(vec![
            "\"",
            "\\",
            "\\u",
            "\\ud83c",
            "{",
            "}",
            "[",
            "]",
            ",",
            ":",
            "-",
            "0",
            "9",
            ".",
            "e",
            "null",
            "true",
            " ",
            "\n",
            "\"id\"",
            "\"kind\"",
            "\"REQ\"",
            "\"#e\"",
            "\"search\"",
        ])
        .prop_map(|s| s.as_bytes().to_vec()),
    ];
    vec((any::<prop::sample::Index>(), 0..6usize, fragment), 1..4)
}

fn parse_everything(bytes: &[u8]) {
    parse_with(bytes, &MessageLimits::default());
    let mut with_search = MessageLimits::default();
    with_search.filter.max_search_bytes = Some(3);
    parse_with(bytes, &with_search);
}

fn parse_with(bytes: &[u8], limits: &MessageLimits) {
    let event = Event::from_json(bytes, &limits.event);
    let filter = Filter::from_json(bytes, &limits.filter);
    let message = ClientMessage::parse(bytes, limits);
    if let Err(error) = &message {
        let mut out = Vec::new();
        error.write_reply(&mut out);
        serde_json::from_slice::<Value>(&out).unwrap();
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        assert_eq!(Event::from_json_str(text, &limits.event), event);
        assert_eq!(Filter::from_json_str(text, &limits.filter), filter);
        assert_eq!(ClientMessage::parse_str(text, limits), message);
    }
}

proptest! {
    #[test]
    fn イベントは_json_エンコードとデコードで元に戻る(event in event()) {
        let json = write(&event);
        prop_assert_eq!(&Event::from_json(&json, &EventLimits::default()), &Ok(event.clone()));
        prop_assert_eq!(reference_parse(&json), Some(event));
    }

    #[test]
    fn 保護タグはどの位置にあっても後続要素によらず検出する(
        mut event in event(),
        at in any::<prop::sample::Index>(),
        rest in vec(text(12), 0..5),
    ) {
        for tag in &mut event.tags {
            if let Some(name) = tag.first_mut().filter(|name| *name == "-") {
                name.push('-');
            }
        }
        prop_assert!(!event.is_protected());
        let at = at.index(event.tags.len() + 1);
        event.tags.insert(at, [vec!["-".to_owned()], rest].concat());
        prop_assert!(event.is_protected());
        let read_back = Event::from_json(&write(&event), &EventLimits::default()).unwrap();
        prop_assert!(read_back.is_protected());
    }

    #[test]
    fn タグ要素の総数が上限ちょうどのときだけ通す(event in event()) {
        let total: usize = event.tags.iter().map(Vec::len).sum();
        let parse = |max_total_tag_elements| {
            let limits = EventLimits { max_total_tag_elements, ..EventLimits::default() };
            Event::from_json(&write(&event), &limits)
        };
        prop_assert_eq!(parse(total), Ok(event.clone()));
        if let Some(max) = total.checked_sub(1) {
            prop_assert_eq!(parse(max), Err(EventError::TooManyTotalTagElements { max }));
        }
    }

    #[test]
    fn シリアライズした_json_は_serde_json_の出力と一致する(event in event()) {
        let expected = format!(
            r#"{{"id":{},"pubkey":{},"created_at":{},"kind":{},"tags":{},"content":{},"sig":{}}}"#,
            json!(hex::encode(&event.id)),
            json!(hex::encode(&event.pubkey)),
            event.created_at,
            event.kind,
            json!(event.tags),
            json!(event.content),
            json!(hex::encode(&event.sig)),
        );
        prop_assert_eq!(String::from_utf8(write(&event)).unwrap(), expected);
    }

    #[test]
    fn id_計算用シリアライズ形式は参照実装と一致する(event in event()) {
        let mut out = Vec::new();
        event.write_id_preimage(&mut out);
        prop_assert_eq!(out, reference_preimage(&event, VerbatimControls));
    }

    #[test]
    fn id_照合はどの経路でも二種類の形式のみを受け付ける(
        mut event in event(),
        before in vec(any::<u8>(), 0..8),
        other in any::<[u8; 32]>(),
    ) {
        let verbatim: [u8; 32] =
            Sha256::digest(reference_preimage(&event, VerbatimControls)).into();
        let standard: [u8; 32] =
            Sha256::digest(reference_preimage(&event, CompactFormatter)).into();
        prop_assert_eq!(event.compute_id(&mut Vec::new()), verbatim);
        for (id, accepted) in [(verbatim, true), (standard, true), (other, false)] {
            event.id = id;
            prop_assert_eq!(event.verify_id(&mut before.clone()).is_ok(), accepted);
            let mut out = before.clone();
            prop_assert_eq!(event.verify_id_and_write_json(&mut out).is_ok(), accepted);
            let written = if accepted { write(&event) } else { Vec::new() };
            prop_assert_eq!(out, [before.clone(), written].concat());
        }
    }

    #[test]
    fn 多くの値と条件とタグの照合は参照実装と一致する(
        conditions in vec(("[a-h]", vec(0..60u8, 0..60)), 0..9),
        tags in vec(("[a-h]", 0..60u8), 0..60),
        sort in any::<bool>(),
    ) {
        let filter = Filter {
            tags: conditions
                .into_iter()
                .map(|(name, values)| {
                    let mut values: Vec<_> =
                        values.iter().map(|v| v.to_string().into_bytes()).collect();
                    if sort {
                        values.sort_unstable();
                    }
                    TagFilter { name: name.as_bytes()[0], values }
                })
                .collect(),
            ..Filter::default()
        };
        let event = Event {
            id: [0; 32],
            pubkey: [0; 32],
            created_at: 0,
            kind: 1,
            tags: tags.into_iter().map(|(name, value)| vec![name, value.to_string()]).collect(),
            content: String::new(),
            sig: [0; 64],
        };
        prop_assert_eq!(filter.matches(&event), reference_matches(&filter, &event));
    }

    #[test]
    fn フィルターは_json_エンコードとデコードで元に戻る(filter in filter()) {
        let json = filter_value(&filter).to_string();
        let mut parsed = Filter::from_json(json.as_bytes(), &FilterLimits::default()).unwrap();
        parsed.tags.sort_by_key(|tag| tag.name);
        prop_assert_eq!(parsed, normalized(&filter));
    }

    #[test]
    fn 先頭が同じ値が多くても_id_と著者を昇順にして重複を除く(
        parts in vec((0..3u8, 0..32usize, any::<u8>()), 0..80),
    ) {
        let values: Vec<[u8; 32]> = parts
            .iter()
            .map(|&(first, at, byte)| {
                let mut value = [first; 32];
                value[at] = byte;
                value
            })
            .collect();
        let filter = Filter {
            ids: Some(values.clone()),
            authors: Some(values),
            ..Filter::default()
        };
        let json = filter_value(&filter).to_string();
        let parsed = Filter::from_json(json.as_bytes(), &FilterLimits::default()).unwrap();
        prop_assert_eq!(parsed, normalized(&filter));
    }

    #[test]
    fn 照合は参照実装と一致する(
        mut filter in filter(),
        mut event in event(),
        copy in any::<[bool; 6]>(),
    ) {
        if copy[0] && let Some(ids) = &mut filter.ids {
            ids.push(event.id);
        }
        if copy[1] && let Some(authors) = &mut filter.authors {
            authors.push(event.pubkey);
        }
        if copy[2] && let Some(kinds) = &mut filter.kinds {
            kinds.push(event.kind);
        }
        if copy[3] {
            for tag in &filter.tags {
                if let Some(value) = tag.values.last() {
                    let value = String::from_utf8(value.clone()).unwrap();
                    event.tags.push(vec![char::from(tag.name).to_string(), value]);
                }
            }
        }
        if copy[4] {
            filter.since = filter.since.map(|since| since.min(event.created_at));
        }
        if copy[5] {
            filter.until = filter.until.map(|until| until.max(event.created_at));
        }
        let expected = reference_matches(&filter, &event);
        prop_assert_eq!(filter.matches(&event), expected);
        prop_assert_eq!(normalized(&filter).matches(&event), expected);
        prop_assert!(!(expected && filter.is_empty_set()));
    }

    #[test]
    fn クライアントメッセージは_json_エンコードとデコードで元に戻る(
        event in event(),
        filters in vec(filter(), 1..4),
        id in text(16).prop_filter("空ではない", |id| !id.is_empty()),
    ) {
        let limits = MessageLimits::default();
        let event_json = String::from_utf8(write(&event)).unwrap();
        prop_assert_eq!(
            ClientMessage::parse(format!("[\"EVENT\",{event_json}]").as_bytes(), &limits),
            Ok(ClientMessage::Event(event))
        );

        let sub = SubscriptionId::new(&id).unwrap();
        let mut request = vec![json!("REQ"), json!(id)];
        request.extend(filters.iter().map(filter_value));
        let request = Value::Array(request).to_string();
        let Ok(ClientMessage::Req(mut parsed)) = ClientMessage::parse(request.as_bytes(), &limits)
        else {
            return Err(TestCaseError::fail(request));
        };
        for filter in &mut parsed.filters {
            filter.tags.sort_by_key(|tag| tag.name);
        }
        prop_assert_eq!(&parsed.id, &sub);
        prop_assert_eq!(parsed.filters, filters.iter().map(normalized).collect::<Vec<_>>());

        prop_assert_eq!(
            ClientMessage::parse(json!(["CLOSE", id]).to_string().as_bytes(), &limits),
            Ok(ClientMessage::Close(sub))
        );
    }

    #[test]
    fn リレーメッセージは有効な_json_になる(
        event in event(),
        sub in text(16),
        message in text(40),
        accepted in any::<bool>(),
        count in any::<u64>(),
    ) {
        let (sub, message) = (sub.as_str(), message.as_str());
        let event_json = write(&event);
        let event_value: Value = serde_json::from_slice(&event_json).unwrap();
        for (relay, expected) in [
            (
                RelayMessage::Event { subscription_id: sub, event_json: &event_json },
                json!(["EVENT", sub, event_value]),
            ),
            (
                RelayMessage::Ok { event_id: &event.id, accepted, message, params: None },
                json!(["OK", hex::encode(&event.id), accepted, message]),
            ),
            (RelayMessage::Eose { subscription_id: sub, hints: &[] }, json!(["EOSE", sub])),
            (
                RelayMessage::Eose { subscription_id: sub, hints: &[EoseHint::Finish] },
                json!(["EOSE", sub, ["finish"]]),
            ),
            (
                RelayMessage::Closed { subscription_id: sub, message, params: Some(message) },
                json!(["CLOSED", sub, message, message]),
            ),
            (RelayMessage::Notice { message }, json!(["NOTICE", message])),
            (
                RelayMessage::Count { subscription_id: sub, count, approximate: false, hll: None },
                json!(["COUNT", sub, { "count": count }]),
            ),
            (RelayMessage::Auth { challenge: message }, json!(["AUTH", message])),
        ] {
            let mut out = Vec::new();
            relay.write_to(&mut out);
            prop_assert_eq!(serde_json::from_slice::<Value>(&out).unwrap(), expected);
        }
    }

    #[test]
    fn 任意のバイト列でパニックしない(bytes in vec(any::<u8>(), 0..200)) {
        parse_everything(&bytes);
    }

    #[test]
    fn 一部が破損した_json_でパニックせず参照実装と同じ判定をする(
        event in event(),
        filter in filter(),
        edits in edits(),
    ) {
        let json = write(&event);
        let broken = mutate(json.clone(), &edits);
        parse_everything(&broken);
        match Event::from_json(&broken, &EventLimits::default()) {
            Err(EventError::DuplicateField(_)) => {}
            result => prop_assert_eq!(result.ok(), reference_parse(&broken)),
        }

        parse_everything(&mutate([b"[\"EVENT\",", &json[..], b"]"].concat(), &edits));
        let filter = filter_value(&filter).to_string();
        let broken = mutate(filter.clone().into_bytes(), &edits);
        parse_everything(&broken);
        match Filter::from_json(&broken, &FilterLimits::default()) {
            Err(FilterError::DuplicateField(_)) => {}
            result => prop_assert_eq!(
                result.ok().map(|filter| normalized(&filter)),
                reference_filter(&broken)
            ),
        }
        parse_everything(&mutate(format!("[\"REQ\",\"s\",{filter}]").into_bytes(), &edits));
        let sync = format!("[\"NEG-OPEN\",\"s\",{filter},\"6100\"]");
        parse_everything(&mutate(sync.into_bytes(), &edits));
    }
}
