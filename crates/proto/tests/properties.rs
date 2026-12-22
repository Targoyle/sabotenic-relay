use std::io;

use proptest::collection::vec;
use proptest::prelude::*;
use sabotenic_proto::{
    ClientMessage, Event, EventError, EventLimits, Filter, FilterLimits, MessageLimits,
    RelayMessage, SubscriptionId, TagFilter, hex,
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
        tags in vec(vec(text(12), 0..5), 0..6),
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
            tags: tags
                .into_iter()
                .map(|(name, values)| TagFilter {
                    name: name.as_bytes()[0],
                    values: values.into_iter().map(String::into_bytes).collect(),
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

fn reference_preimage(event: &Event) -> Vec<u8> {
    let mut out = Vec::new();
    json!([
        0,
        hex::encode(&event.pubkey),
        event.created_at,
        event.kind,
        event.tags,
        event.content
    ])
    .serialize(&mut Serializer::with_formatter(&mut out, VerbatimControls))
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
    Some(Event {
        id: bytes(value.get("id")?)?,
        pubkey: bytes(value.get("pubkey")?)?,
        created_at: value.get("created_at")?.as_u64()?,
        kind: value.get("kind")?.as_u64()?.try_into().ok()?,
        tags: serde_json::from_value(value.get("tags")?.clone()).ok()?,
        content: value.get("content")?.as_str()?.to_owned(),
        sig: bytes(value.get("sig")?)?,
    })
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
    let limits = MessageLimits::default();
    let event = Event::from_json(bytes, &limits.event);
    let filter = Filter::from_json(bytes, &limits.filter);
    let message = ClientMessage::parse(bytes, &limits);
    if let Err(error) = &message {
        let mut out = Vec::new();
        error.write_reply(&mut out);
        serde_json::from_slice::<Value>(&out).unwrap();
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        assert_eq!(Event::from_json_str(text, &limits.event), event);
        assert_eq!(Filter::from_json_str(text, &limits.filter), filter);
        assert_eq!(ClientMessage::parse_str(text, &limits), message);
    }
}

proptest! {
    #[test]
    fn イベントは_json_にして読むと元に戻る(event in event()) {
        let json = write(&event);
        prop_assert_eq!(&Event::from_json(&json, &EventLimits::default()), &Ok(event.clone()));
        prop_assert_eq!(reference_parse(&json), Some(event));
    }

    #[test]
    fn 書いた_json_は_serde_json_の書いたものと同じ(event in event()) {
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
    fn id_の計算の形は参照実装と一致する(event in event()) {
        let mut out = Vec::new();
        event.write_id_preimage(&mut out);
        prop_assert_eq!(out, reference_preimage(&event));
    }

    #[test]
    fn json_と_id_を一度に作っても別々に作ったものと同じ(
        event in event(),
        before in vec(any::<u8>(), 0..8),
    ) {
        let mut out = before.clone();
        let id = event.write_json_and_compute_id(&mut out);
        let expected: [u8; 32] = Sha256::digest(reference_preimage(&event)).into();
        prop_assert_eq!(id, expected);
        prop_assert_eq!(event.compute_id(&mut Vec::new()), expected);
        prop_assert_eq!(out, [before, write(&event)].concat());
    }

    #[test]
    fn フィルターは_json_にして読むと元に戻る(filter in filter()) {
        let json = filter_value(&filter).to_string();
        let mut parsed = Filter::from_json(json.as_bytes(), &FilterLimits::default()).unwrap();
        prop_assert!(!parsed.has_search);
        parsed.filter.tags.sort_by_key(|tag| tag.name);
        prop_assert_eq!(parsed.filter, normalized(&filter));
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
    fn クライアントのメッセージは_json_にして読むと元に戻る(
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
    fn リレーのメッセージは正しい_json_になる(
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
                RelayMessage::Ok { event_id: &event.id, accepted, message },
                json!(["OK", hex::encode(&event.id), accepted, message]),
            ),
            (RelayMessage::Eose { subscription_id: sub }, json!(["EOSE", sub])),
            (
                RelayMessage::Closed { subscription_id: sub, message },
                json!(["CLOSED", sub, message]),
            ),
            (RelayMessage::Notice { message }, json!(["NOTICE", message])),
            (
                RelayMessage::Count { subscription_id: sub, count, approximate: false },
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
    fn 任意のバイト列で_panic_しない(bytes in vec(any::<u8>(), 0..200)) {
        parse_everything(&bytes);
    }

    #[test]
    fn 一部が壊れた_json_で_panic_せず参照実装と同じ判断をする(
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
        parse_everything(&mutate(filter.clone().into_bytes(), &edits));
        parse_everything(&mutate(format!("[\"REQ\",\"s\",{filter}]").into_bytes(), &edits));
    }
}
