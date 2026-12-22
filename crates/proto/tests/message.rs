use std::collections::HashMap;

use sabotenic_proto::signing::SigningKey;
use sabotenic_proto::{
    ClientMessage, ClientMessageError, ErrorReply, Event, EventError, EventField, EventLimits,
    Filter, FilterError, FilterField, InvalidSubscriptionId, MessageErrorKind, MessageLimits,
    RelayMessage, Request, SubscriptionId, hex,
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

fn write(message: RelayMessage<'_>) -> String {
    let mut out = Vec::new();
    message.write_to(&mut out);
    String::from_utf8(out).unwrap()
}

#[test]
fn event_と_auth_を読む() {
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
fn req_と_count_と_close_を読む() {
    let request = Request {
        id: sub("s1"),
        filters: vec![
            Filter {
                kinds: Some(vec![1]),
                ..Filter::default()
            },
            Filter::default(),
        ],
        has_search: false,
    };
    assert_eq!(
        parse(r#"["REQ","s1",{"kinds":[1]},{}]"#),
        Ok(ClientMessage::Req(request.clone()))
    );
    assert_eq!(
        parse(r#" [ "COUNT" , "s1" , { "kinds" : [ 1 ] } , { } ] "#),
        Ok(ClientMessage::Count(request.clone()))
    );
    assert_eq!(
        parse(r#"["REQ","s1",{"kinds":[1],"search":"x"},{}]"#),
        Ok(ClientMessage::Req(Request {
            has_search: true,
            ..request
        }))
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
        assert_eq!(
            error(&format!("[\"REQ\",\"{ng}\",{{}}]")),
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
    let map = HashMap::from([(sub("s1"), 1)]);
    assert_eq!(map.get("s1"), Some(&1));
}

#[test]
fn 相手が分からなければ_notice() {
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
fn event_が壊れていても_id_が読めれば_ok_で返す() {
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
fn req_が壊れていても購読_id_が読めれば_closed_で返す() {
    use MessageErrorKind::{InvalidJson, MissingElement};
    let closed = ErrorReply::Closed(sub("s1"));
    let filter = MessageErrorKind::Filter;
    for label in ["REQ", "COUNT"] {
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
                ",{\"since\":1,\"since\":2}",
                filter(FilterError::DuplicateField(FilterField::Since)),
            ),
            (",{", InvalidJson),
            (",", InvalidJson),
        ] {
            assert_eq!(
                error(&format!("[\"{label}\",\"s1\"{rest}]")),
                (kind, closed.clone()),
                "{rest}"
            );
        }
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
            ErrorReply::Closed(sub("s1"))
        ))
    );
}

#[test]
fn 壊れた_utf8_は受け付けない() {
    let error = ClientMessage::parse(b"[\"CLOSE\",\"\xff\"]", &MessageLimits::default());
    assert_eq!(error, Err(MessageErrorKind::InvalidUtf8.into()));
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
            },
            format!(r#"["OK","{hex}",true,""]"#),
        ),
        (
            RelayMessage::Ok {
                event_id: &id,
                accepted: false,
                message: "blocked: \n\u{1}",
            },
            format!(r#"["OK","{hex}",false,"blocked: \n\u0001"]"#),
        ),
        (
            RelayMessage::Eose {
                subscription_id: "あ",
            },
            r#"["EOSE","あ"]"#.to_owned(),
        ),
        (
            RelayMessage::Closed {
                subscription_id: "s",
                message: "error: x",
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
            },
            r#"["COUNT","s",{"count":238}]"#.to_owned(),
        ),
        (
            RelayMessage::Count {
                subscription_id: "s",
                count: 0,
                approximate: true,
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
fn event_は分けて組み立てても同じ() {
    let json = json(&event());
    let mut parts = Vec::new();
    RelayMessage::write_event_prefix("s1", &mut parts);
    parts.extend_from_slice(json.as_bytes());
    parts.extend_from_slice(RelayMessage::EVENT_SUFFIX);
    let whole = write(RelayMessage::Event {
        subscription_id: "s1",
        event_json: json.as_bytes(),
    });
    assert_eq!(whole.as_bytes(), parts);
}
