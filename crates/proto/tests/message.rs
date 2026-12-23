use std::collections::HashMap;

use sabotenic_proto::signing::SigningKey;
use sabotenic_proto::{
    ClientMessage, ClientMessageError, EoseHint, ErrorReply, Event, EventError, EventField,
    EventLimits, Filter, FilterError, FilterField, HyperLogLog, InvalidSubscriptionId,
    MessageErrorKind, MessageLimits, RelayMessage, Request, RequestKind, SubscriptionId, hex,
};

fn parse(message: &str) -> Result<ClientMessage, ClientMessageError> {
    ClientMessage::parse(message.as_bytes(), &MessageLimits::default())
}

fn error(message: &str) -> (MessageErrorKind, ErrorReply) {
    let error = parse(message).expect_err(message);
    (error.kind, error.reply)
}

fn event() -> Event {
    SigningKey::from_seed(1).sign_event(
        1_700_000_000,
        1,
        vec![vec!["t".into(), "x]".into()]],
        "a \"quoted\" ] text",
    )
}

fn json(event: &Event) -> String {
    let mut out = Vec::new();
    event.write_json(&mut out);
    String::from_utf8(out).unwrap()
}

fn sub(id: &str) -> SubscriptionId {
    SubscriptionId::new(id).unwrap()
}

fn closed(request: RequestKind, subscription_id: &str) -> ErrorReply {
    ErrorReply::Closed {
        request,
        subscription_id: subscription_id.into(),
    }
}

const REQUEST_LABELS: [(&str, RequestKind); 2] =
    [("REQ", RequestKind::Req), ("COUNT", RequestKind::Count)];

fn write(message: RelayMessage<'_>) -> String {
    let mut out = Vec::new();
    message.write_to(&mut out);
    String::from_utf8(out).unwrap()
}

#[test]
fn 不正なメッセージでも種別名を取得できる() {
    for (message, label) in [
        ("[\"EVENT\",{}]", Some("EVENT")),
        (" [ \"REQ\"", Some("REQ")),
        ("[\"\"]", Some("")),
        ("[1]", None),
        ("[\"EVENT", None),
        ("", None),
    ] {
        assert_eq!(ClientMessage::label_of(message), label, "{message}");
    }
}

#[test]
fn event_と_auth_をデコードする() {
    let event = event();
    let json = json(&event);
    for message in [
        format!("[\"EVENT\",{json}]"),
        format!(" [ \"EVENT\" ,\n{json}\t] \r\n"),
    ] {
        assert_eq!(parse(&message), Ok(ClientMessage::Event(event.clone())));
    }
    assert_eq!(
        parse(&format!("[\"AUTH\",{json}]")),
        Ok(ClientMessage::Auth(event))
    );
}

#[test]
fn req_と_count_と_close_をデコードする() {
    let request = Request {
        id: sub("s1"),
        filters: vec![
            Filter {
                kinds: Some(vec![1]),
                ..Filter::default()
            },
            Filter::default(),
        ],
    };
    assert_eq!(
        parse(r#"["REQ","s1",{"kinds":[1]},{}]"#),
        Ok(ClientMessage::Req(request.clone()))
    );
    assert_eq!(
        parse(r#" [ "COUNT" , "s1" , { "kinds" : [ 1 ] } , { } ] "#),
        Ok(ClientMessage::Count(request))
    );
    assert_eq!(
        parse(r#"["CLOSE","s\u0031"]"#),
        Ok(ClientMessage::Close(sub("s1")))
    );
}

#[test]
fn 購読_id_の長さ() {
    for ok in [
        "a",
        " ",
        "\0",
        &"a".repeat(64),
        &"あ".repeat(64),
        &"🌵".repeat(64),
    ] {
        assert_eq!(SubscriptionId::new(ok).unwrap().as_str(), ok);
    }
    for ng in [
        "",
        &"a".repeat(65),
        &"あ".repeat(65),
        &"🌵".repeat(65),
        &"a".repeat(100_000),
    ] {
        assert_eq!(SubscriptionId::new(ng), Err(InvalidSubscriptionId));
    }
    let map = HashMap::from([(sub("s1"), 1)]);
    assert_eq!(map.get("s1"), Some(&1));
}

#[test]
fn 購読_id_が文字列であれば不正値でも_closed_を返す() {
    for ng in ["", &"a".repeat(65), &"あ".repeat(65), &"a".repeat(100_000)] {
        for (label, request) in REQUEST_LABELS {
            for rest in ["", ",{}", ",1", ",{\"limit\":-1}"] {
                assert_eq!(
                    error(&format!("[\"{label}\",\"{ng}\"{rest}]")),
                    (MessageErrorKind::InvalidSubscriptionId, closed(request, ng))
                );
            }
        }
        assert_eq!(
            error(&format!("[\"CLOSE\",\"{ng}\"]")),
            (MessageErrorKind::InvalidSubscriptionId, ErrorReply::Notice)
        );
    }
    for ng in ["1", "null", "{}", "[\"a\"]"] {
        for label in ["REQ", "COUNT", "CLOSE"] {
            assert_eq!(
                error(&format!("[\"{label}\",{ng}]")),
                (MessageErrorKind::InvalidSubscriptionId, ErrorReply::Notice)
            );
        }
    }
}

#[test]
fn 対象メッセージが特定できなければ_notice_を返す() {
    use MessageErrorKind::*;
    for (message, kind) in [
        ("", InvalidShape),
        ("{}", InvalidShape),
        ("[]", InvalidShape),
        ("[1]", InvalidShape),
        ("[\"EVENT", InvalidShape),
        ("\"EVENT\"", InvalidShape),
        ("[\"HELLO\"]", UnknownType),
        ("[\"\"]", UnknownType),
        ("[\"event\",{}]", UnknownType),
        ("[\"EVENT\"]", MissingElement),
        ("[\"EVENT\" ]", MissingElement),
        ("[\"EVENT\"", InvalidJson),
        ("[\"EVENT\"{}]", InvalidJson),
        ("[\"EVENT\",]", Event(EventError::InvalidJson)),
        ("[\"EVENT\",[]]", Event(EventError::NotAnObject)),
        ("[\"EVENT\",\"x\"]", Event(EventError::NotAnObject)),
        (
            "[\"EVENT\",{}]",
            Event(EventError::MissingField(EventField::Id)),
        ),
        ("[\"AUTH\",\"challenge\"]", Event(EventError::NotAnObject)),
        ("[\"REQ\"]", MissingElement),
        ("[\"COUNT\"]", MissingElement),
        ("[\"CLOSE\"]", MissingElement),
        ("[\"REQ\"", InvalidJson),
        ("[\"REQ\" \"s\",{}]", InvalidJson),
        ("[\"CLOSE\",\"s\",1]", ExtraElement),
        ("[\"CLOSE\",\"s\"", InvalidJson),
        ("[\"CLOSE\",\"s\"]]", InvalidJson),
    ] {
        assert_eq!(error(message), (kind, ErrorReply::Notice), "{message}");
    }
}

#[test]
fn event_が不正でも_id_を読めれば_ok_を返す() {
    let good = event();
    let id = good.id;
    let json = json(&good);
    let id_member = format!("\"id\":\"{}\",", hex::encode(&id));
    for label in ["EVENT", "AUTH"] {
        for (broken, kind) in [
            (
                json.replace("\"sig\"", "\"gis\""),
                EventError::MissingField(EventField::Sig),
            ),
            (
                json.replace("\"kind\":1", "\"kind\":-1"),
                EventError::InvalidField(EventField::Kind),
            ),
            (
                format!("{{\"kind\":null,{id_member}\"tags\":0}}"),
                EventError::InvalidField(EventField::Kind),
            ),
            (format!("{{{id_member}\"tags\":[["), EventError::InvalidJson),
            (format!("{json},1"), EventError::InvalidJson),
        ] {
            assert_eq!(
                error(&format!("[\"{label}\",{broken}]")),
                (MessageErrorKind::Event(kind), ErrorReply::Ok(id)),
                "{broken}"
            );
        }
        assert_eq!(
            error(&format!("[\"{label}\",{{{id_member}")),
            (MessageErrorKind::InvalidJson, ErrorReply::Ok(id))
        );
        assert_eq!(
            error(&format!("[\"{label}\",{{\"x\":?,{id_member}\"y\":0}}]")),
            (
                MessageErrorKind::Event(EventError::InvalidJson),
                ErrorReply::Notice
            )
        );
        assert_eq!(
            error(&format!("[\"{label}\",{{\"id\":\"xyz\"}}]")),
            (
                MessageErrorKind::Event(EventError::InvalidField(EventField::Id)),
                ErrorReply::Notice
            )
        );
    }
}

#[test]
fn req_と_count_が不正でも購読_id_を読めれば_closed_を返す() {
    use MessageErrorKind::{InvalidJson, MissingElement};
    let filter = MessageErrorKind::Filter;
    for (label, request) in REQUEST_LABELS {
        for (rest, kind) in [
            ("", MissingElement),
            (",1", filter(FilterError::NotAnObject)),
            (",{},null", filter(FilterError::NotAnObject)),
            (",{\"kinds\":[1]},[]", filter(FilterError::NotAnObject)),
            (
                ",{\"ids\":[\"x\"]}",
                filter(FilterError::InvalidField(FilterField::Ids)),
            ),
            (
                ",{},{\"#p\":[\"x\"]}",
                filter(FilterError::InvalidField(FilterField::Tag(b'p'))),
            ),
            (
                ",{\"since\":1,\"since\":2}",
                filter(FilterError::DuplicateField(FilterField::Since)),
            ),
            (
                ",{\"since\":1e400}",
                filter(FilterError::InvalidField(FilterField::Since)),
            ),
            (",{},{\"#emoji\":[]}", filter(FilterError::UnknownField)),
            (
                ",{\"search\":\"x\"}",
                filter(FilterError::SearchNotSupported),
            ),
            (",{", InvalidJson),
            (",", InvalidJson),
        ] {
            assert_eq!(
                error(&format!("[\"{label}\",\"s1\"{rest}]")),
                (kind, closed(request, "s1")),
                "{rest}"
            );
        }
    }
}

#[test]
fn id_が重複するイベントは先頭の_id_を返す() {
    let (first, second) = ("ab".repeat(32), "cd".repeat(32));
    assert_eq!(
        error(&format!(
            "[\"EVENT\",{{\"id\":\"{first}\",\"kind\":1,\"id\":\"{second}\"}}]"
        )),
        (
            MessageErrorKind::Event(EventError::DuplicateField(EventField::Id)),
            ErrorReply::Ok([0xab; 32])
        )
    );
}

#[test]
fn 深いネストでスタックオーバーフローしない() {
    let limits = MessageLimits {
        max_bytes: 10_000_000,
        event: EventLimits {
            max_bytes: 10_000_000,
            ..EventLimits::default()
        },
        ..MessageLimits::default()
    };
    let depth = 1_000_000;
    let deep = format!("{}{}", "[".repeat(depth), "]".repeat(depth));
    let id = "ab".repeat(32);
    for (message, kind, reply) in [
        (
            format!("[\"REQ\",\"s1\",{deep}]"),
            MessageErrorKind::Filter(FilterError::NotAnObject),
            closed(RequestKind::Req, "s1"),
        ),
        (
            format!("[\"COUNT\",\"s1\",{{\"limit\":{deep}}}]"),
            MessageErrorKind::Filter(FilterError::InvalidField(FilterField::Limit)),
            closed(RequestKind::Count, "s1"),
        ),
        (
            format!("[\"REQ\",{deep}]"),
            MessageErrorKind::InvalidSubscriptionId,
            ErrorReply::Notice,
        ),
        (
            format!("[\"CLOSE\",\"s1\",{deep}]"),
            MessageErrorKind::ExtraElement,
            ErrorReply::Notice,
        ),
        (
            format!("[\"EVENT\",{{\"kind\":0.5,\"x\":{deep},\"id\":\"{id}\"}}]"),
            MessageErrorKind::Event(EventError::InvalidField(EventField::Kind)),
            ErrorReply::Ok([0xab; 32]),
        ),
        (
            format!("[\"EVENT\",{{\"x\":{}", "[".repeat(depth)),
            MessageErrorKind::InvalidJson,
            ErrorReply::Notice,
        ),
    ] {
        let error = ClientMessage::parse(message.as_bytes(), &limits).unwrap_err();
        assert_eq!((error.kind, error.reply), (kind, reply));
    }
}

#[test]
fn 値の総数をカウントして上限を適用する() {
    let limits = MessageLimits {
        max_total_values: 5,
        ..MessageLimits::default()
    };
    let parse = |filters: &str| {
        ClientMessage::parse(format!("[\"REQ\",\"s1\",{filters}]").as_bytes(), &limits)
            .map_err(|e| (e.kind, e.reply))
    };
    let Ok(ClientMessage::Req(request)) = parse(r##"{"kinds":[1,2],"#t":["a"]},{"#t":["a","a"]}"##)
    else {
        panic!();
    };
    assert_eq!(request.value_count(), 4);
    for over in [
        r##"{"kinds":[1,2],"#t":["a"]},{"#t":["a","b","c"]}"##,
        r#"{"kinds":[1,1,1,1,1,1]}"#,
    ] {
        assert_eq!(
            parse(over),
            Err((
                MessageErrorKind::Filter(FilterError::TooManyTotalValues { max: 5 }),
                closed(RequestKind::Req, "s1")
            ))
        );
    }
}

#[test]
fn 上限() {
    let event = event();
    let json = json(&event);
    let message = format!("[\"EVENT\", {json} ]");
    let limits = MessageLimits {
        max_bytes: message.len(),
        max_filters: 2,
        event: EventLimits {
            max_bytes: json.len(),
            ..EventLimits::default()
        },
        ..MessageLimits::default()
    };
    let parse = |message: &str, limits: &MessageLimits| {
        ClientMessage::parse(message.as_bytes(), limits).map_err(|e| (e.kind, e.reply))
    };
    assert_eq!(
        parse(&message, &limits),
        Ok(ClientMessage::Event(event.clone()))
    );

    let max = message.len() - 1;
    let mut small = limits.clone();
    small.max_bytes = max;
    assert_eq!(
        parse(&message, &small),
        Err((MessageErrorKind::TooLarge { max }, ErrorReply::Notice))
    );

    let max = json.len() - 1;
    let mut small = limits.clone();
    small.event.max_bytes = max;
    assert_eq!(
        parse(&message, &small),
        Err((
            MessageErrorKind::Event(EventError::TooLarge { max }),
            ErrorReply::Ok(event.id)
        ))
    );

    assert!(parse(r#"["REQ","s1",{},{}]"#, &limits).is_ok());
    assert_eq!(
        parse(r#"["REQ","s1",{},{},{}]"#, &limits),
        Err((
            MessageErrorKind::TooManyFilters { max: 2 },
            closed(RequestKind::Req, "s1")
        ))
    );
}

#[test]
fn 不正な_utf8_を拒否しつつサイズ制限を先に検査する() {
    let bytes = b"[\"CLOSE\",\"\xff\"]";
    let parse = |max_bytes| {
        let limits = MessageLimits {
            max_bytes,
            ..MessageLimits::default()
        };
        ClientMessage::parse(bytes, &limits)
    };
    assert_eq!(
        parse(bytes.len()),
        Err(MessageErrorKind::InvalidUtf8.into())
    );
    let max = bytes.len() - 1;
    assert_eq!(parse(max), Err(MessageErrorKind::TooLarge { max }.into()));
}

#[test]
fn 失敗への応答を組み立てる() {
    let reply = |message: &str| {
        let mut out = Vec::new();
        parse(message).unwrap_err().write_reply(&mut out);
        String::from_utf8(out).unwrap()
    };
    assert_eq!(
        reply("[\"HELLO\"]"),
        r#"["NOTICE","invalid: unknown message type"]"#
    );
    let id = "ab".repeat(32);
    assert_eq!(
        reply(&format!("[\"EVENT\",{{\"id\":\"{id}\"}}]")),
        format!(r#"["OK","{id}",false,"invalid: event has no `pubkey`"]"#)
    );
    assert_eq!(
        reply(r#"["REQ","a\"b",{"limit":-1}]"#),
        r#"["CLOSED","a\"b","invalid: filter has an invalid `limit`"]"#
    );
    assert_eq!(
        reply(r#"["COUNT","",{}]"#),
        r#"["CLOSED","","invalid: subscription id must be a string of 1 to 64 characters"]"#
    );
    assert_eq!(
        reply(r##"["REQ","s1",{"#emoji":["x"]}]"##),
        r#"["CLOSED","s1","unsupported: filter contains unknown elements"]"#
    );
    assert_eq!(
        reply(r#"["REQ","s1",{"search":"x"}]"#),
        r#"["CLOSED","s1","unsupported: filter contains `search`"]"#
    );
    let mut limits = MessageLimits::default();
    limits.filter.max_search_bytes = Some(3);
    let mut out = Vec::new();
    ClientMessage::parse(br#"["REQ","s1",{"search":"long"}]"#, &limits)
        .unwrap_err()
        .write_reply(&mut out);
    assert_eq!(
        String::from_utf8(out).unwrap(),
        r#"["CLOSED","s1","invalid: filter has a `search` longer than 3 bytes"]"#
    );
}

#[test]
fn 失敗の理由とは別の文言と追加要素でも_同じ宛先に応答できる() {
    let id = "ab".repeat(32);
    for (message, expected) in [
        (r#"["HELLO"]"#, r#"["NOTICE","slow: down"]"#.to_owned()),
        (
            r#"["REQ","a\"b",{"limit":-1}]"#,
            r#"["CLOSED","a\"b","slow: down","20"]"#.to_owned(),
        ),
        (
            &format!(r#"["EVENT",{{"id":"{id}"}}]"#),
            format!(r#"["OK","{id}",false,"slow: down","20"]"#),
        ),
    ] {
        let mut out = Vec::new();
        let (_, reply) = error(message);
        reply.write_to("slow: down", Some("20"), &mut out);
        assert_eq!(String::from_utf8(out).unwrap(), expected);
    }
}

#[test]
fn リレーからのメッセージ() {
    let id = [0xab; 32];
    let hex = "ab".repeat(32);
    for (message, expected) in [
        (
            RelayMessage::Event {
                subscription_id: "s\"1",
                event_json: br#"{"id":1}"#,
            },
            r#"["EVENT","s\"1",{"id":1}]"#.to_owned(),
        ),
        (
            RelayMessage::Ok {
                event_id: &id,
                accepted: true,
                message: "",
                params: None,
            },
            format!(r#"["OK","{hex}",true,""]"#),
        ),
        (
            RelayMessage::Ok {
                event_id: &id,
                accepted: false,
                message: "blocked: \n\u{1}",
                params: None,
            },
            format!(r#"["OK","{hex}",false,"blocked: \n\u0001"]"#),
        ),
        (
            RelayMessage::Ok {
                event_id: &id,
                accepted: false,
                message: "rate-limited: slow down",
                params: Some("1000"),
            },
            format!(r#"["OK","{hex}",false,"rate-limited: slow down","1000"]"#),
        ),
        (
            RelayMessage::Closed {
                subscription_id: "s",
                message: "rate-limited: slow down",
                params: Some("2500"),
            },
            r#"["CLOSED","s","rate-limited: slow down","2500"]"#.to_owned(),
        ),
        (
            RelayMessage::Eose {
                subscription_id: "あ",
                hints: &[],
            },
            r#"["EOSE","あ"]"#.to_owned(),
        ),
        (
            RelayMessage::Eose {
                subscription_id: "s",
                hints: &[EoseHint::Finish],
            },
            r#"["EOSE","s",["finish"]]"#.to_owned(),
        ),
        (
            RelayMessage::Eose {
                subscription_id: "s",
                hints: &[EoseHint::More],
            },
            r#"["EOSE","s",["more"]]"#.to_owned(),
        ),
        (
            RelayMessage::Eose {
                subscription_id: "s",
                hints: &[EoseHint::More, EoseHint::Finish],
            },
            r#"["EOSE","s",["more","finish"]]"#.to_owned(),
        ),
        (
            RelayMessage::Eose {
                subscription_id: "s",
                hints: &[EoseHint::Auth, EoseHint::Finish],
            },
            r#"["EOSE","s",["auth","finish"]]"#.to_owned(),
        ),
        (
            RelayMessage::Closed {
                subscription_id: "s",
                message: "error: x",
                params: None,
            },
            r#"["CLOSED","s","error: x"]"#.to_owned(),
        ),
        (
            RelayMessage::Notice { message: "a\\b" },
            r#"["NOTICE","a\\b"]"#.to_owned(),
        ),
        (
            RelayMessage::Count {
                subscription_id: "s",
                count: 238,
                approximate: false,
                hll: None,
            },
            r#"["COUNT","s",{"count":238}]"#.to_owned(),
        ),
        (
            RelayMessage::Count {
                subscription_id: "s",
                count: 0,
                approximate: true,
                hll: None,
            },
            r#"["COUNT","s",{"count":0,"approximate":true}]"#.to_owned(),
        ),
        (
            RelayMessage::Auth { challenge: "abc" },
            r#"["AUTH","abc"]"#.to_owned(),
        ),
    ] {
        assert_eq!(write(message), expected);
    }
}

#[test]
fn event_は分割して組み立てても同じ結果になる() {
    let json = json(&event());
    for subscription_id in ["s1", "a\"b\\", "\0\n\u{1f}\u{7f}", "あ🌵", "],["] {
        let mut parts = Vec::new();
        RelayMessage::write_event_prefix(subscription_id, &mut parts);
        parts.extend_from_slice(json.as_bytes());
        parts.extend_from_slice(RelayMessage::EVENT_SUFFIX);
        let whole = write(RelayMessage::Event {
            subscription_id,
            event_json: json.as_bytes(),
        });
        assert_eq!(whole.as_bytes(), parts);
        let value: serde_json::Value = serde_json::from_str(&whole).unwrap();
        assert_eq!(value[0], "EVENT");
        assert_eq!(value[1], subscription_id);
        assert_eq!(
            value[2],
            serde_json::from_str::<serde_json::Value>(&json).unwrap()
        );
        assert_eq!(value.as_array().unwrap().len(), 3);
    }
}

fn hll_of_count(filters: &str) -> Option<HyperLogLog> {
    match parse(&format!(r#"["COUNT","c",{filters}]"#)).unwrap() {
        ClientMessage::Count(request) => HyperLogLog::for_filters(&request.filters),
        other => panic!("COUNT のはず: {other:?}"),
    }
}

#[test]
fn count_応答の_hll_は_256_個のレジスタを順に並べた小文字の_16_進数になる() {
    let target = "0".repeat(64);
    let mut hll = hll_of_count(&format!(r##"{{"#e":["{target}"],"kinds":[7]}}"##)).unwrap();
    let empty = write(RelayMessage::Count {
        subscription_id: "s",
        count: 0,
        approximate: false,
        hll: Some(&hll),
    });
    let zeros = "00".repeat(256);
    assert_eq!(
        empty,
        format!(r#"["COUNT","s",{{"count":0,"hll":"{zeros}"}}]"#)
    );

    let mut pubkey = [0xff; 32];
    pubkey[8..11].copy_from_slice(&[1, 0, 0b0000_1000]);
    hll.add(&pubkey);
    pubkey[8..11].copy_from_slice(&[255, 1, 0]);
    hll.add(&pubkey);
    let both = write(RelayMessage::Count {
        subscription_id: "s",
        count: 2,
        approximate: true,
        hll: Some(&hll),
    });
    let middle = "00".repeat(253);
    assert_eq!(
        both,
        format!(r#"["COUNT","s",{{"count":2,"approximate":true,"hll":"000d{middle}08"}}]"#)
    );
}

#[test]
fn タグ条件が複数あるときはメッセージに先に書かれた条件でオフセットが決まる() {
    let register_index_is_the_offset: [u8; 32] = std::array::from_fn(|at| at as u8);
    let (zeros, ones) = ("0".repeat(64), "f".repeat(64));
    let e = format!(r##""#e":["{zeros}"]"##);
    let p = format!(r##""#p":["{ones}"]"##);
    for (filter, offset) in [
        (format!("{{{e},{p}}}"), 8),
        (format!("{{{p},{e}}}"), 23),
        (format!(r#"{{{p},"kinds":[7],"limit":1,{e}}}"#), 23),
        (format!(r##"{{"#e":["{zeros}","{zeros}"]}}"##), 8),
    ] {
        let mut hll = hll_of_count(&filter).unwrap();
        hll.add(&register_index_is_the_offset);
        let set = hll.registers().iter().position(|rank| *rank != 0);
        assert_eq!(set, Some(offset), "{filter}");
    }
    for filters in [
        r#"{"kinds":[7]}"#.to_owned(),
        format!(r##"{{"#e":["{zeros}","{ones}"]}}"##),
        r##"{"#t":[]}"##.to_owned(),
        format!("{{{e}}},{{{e}}}"),
    ] {
        assert_eq!(hll_of_count(&filters), None, "{filters}");
    }
}
