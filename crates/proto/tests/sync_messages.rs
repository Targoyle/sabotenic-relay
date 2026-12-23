use sabotenic_proto::{
    ClientMessage, ErrorReply, Filter, FilterError, FilterField, MessageErrorKind, MessageLimits,
    RelayMessage, SubscriptionId, SyncMessage, SyncRequest,
};
use serde_json::Value;

fn parse(message: &str) -> Result<ClientMessage, (MessageErrorKind, ErrorReply)> {
    parse_with(message, &MessageLimits::default())
}

fn parse_with(
    message: &str,
    limits: &MessageLimits,
) -> Result<ClientMessage, (MessageErrorKind, ErrorReply)> {
    ClientMessage::parse(message.as_bytes(), limits).map_err(|error| (error.kind, error.reply))
}

fn sub(id: &str) -> SubscriptionId {
    SubscriptionId::new(id).unwrap()
}

fn neg_err(id: &str) -> ErrorReply {
    ErrorReply::NegErr {
        subscription_id: id.into(),
    }
}

fn write(message: RelayMessage<'_>) -> String {
    let mut out = Vec::new();
    message.write_to(&mut out);
    String::from_utf8(out).unwrap()
}

#[test]
fn neg_open_と_neg_msg_と_neg_close_をデコードする() {
    assert_eq!(
        parse(r#"["NEG-OPEN","s1",{"kinds":[1],"limit":5},"6100Ff"]"#),
        Ok(ClientMessage::NegOpen(SyncRequest {
            id: sub("s1"),
            filter: Filter {
                kinds: Some(vec![1]),
                limit: Some(5),
                ..Filter::default()
            },
            message: vec![0x61, 0, 0xff],
        }))
    );
    assert_eq!(
        parse(r#" [ "NEG-MSG" , "s1" , "\u00361" ] "#),
        Ok(ClientMessage::NegMsg(SyncMessage {
            id: sub("s1"),
            message: vec![0x61],
        }))
    );
    assert_eq!(
        parse(r#"["NEG-MSG","s1",""]"#),
        Ok(ClientMessage::NegMsg(SyncMessage {
            id: sub("s1"),
            message: vec![],
        }))
    );
    assert_eq!(
        parse(r#"["NEG-CLOSE","s1"]"#),
        Ok(ClientMessage::NegClose(sub("s1")))
    );
}

#[test]
fn neg_open_と_neg_msg_が不正でも購読_id_を読めれば_neg_err_を返す() {
    use MessageErrorKind::{
        ExtraElement, InvalidJson, InvalidSubscriptionId, InvalidSyncMessage, MissingElement,
    };
    let filter = MessageErrorKind::Filter;
    for (message, kind) in [
        (r#"["NEG-OPEN","s1"]"#, MissingElement),
        (r#"["NEG-OPEN","s1",{}]"#, MissingElement),
        (r#"["NEG-OPEN","s1",{},"61",1]"#, ExtraElement),
        (r#"["NEG-OPEN","s1",{},{},"61"]"#, InvalidSyncMessage),
        (r#"["NEG-OPEN","s1",{"limit":1},61]"#, InvalidSyncMessage),
        (r#"["NEG-OPEN","s1",{},null]"#, InvalidSyncMessage),
        (r#"["NEG-OPEN","s1",{},"6"]"#, InvalidSyncMessage),
        (r#"["NEG-OPEN","s1",{},"zz"]"#, InvalidSyncMessage),
        (r#"["NEG-OPEN","s1",{},"61"#, InvalidJson),
        (r#"["NEG-OPEN","s1",{},]"#, InvalidJson),
        (
            r#"["NEG-OPEN","s1","61"]"#,
            filter(FilterError::NotAnObject),
        ),
        (
            r#"["NEG-OPEN","s1",{"kinds":"x"},"61"]"#,
            filter(FilterError::InvalidField(FilterField::Kinds)),
        ),
        (
            r#"["NEG-OPEN","s1",{"search":"x"},"61"]"#,
            filter(FilterError::SearchNotSupported),
        ),
        (r#"["NEG-MSG","s1"]"#, MissingElement),
        (r#"["NEG-MSG","s1",{}]"#, InvalidSyncMessage),
        (r#"["NEG-MSG","s1","0g"]"#, InvalidSyncMessage),
        (r#"["NEG-MSG","s1","61","61"]"#, ExtraElement),
        (r#"["NEG-MSG","s1","61""#, InvalidJson),
    ] {
        assert_eq!(parse(message), Err((kind, neg_err("s1"))), "{message}");
    }
    let long = "a".repeat(65);
    for ng in ["", &long] {
        for rest in [r#",{},"61""#, r#","61""#, ""] {
            for label in ["NEG-OPEN", "NEG-MSG"] {
                assert_eq!(
                    parse(&format!(r#"["{label}","{ng}"{rest}]"#)),
                    Err((InvalidSubscriptionId, neg_err(ng)))
                );
            }
        }
    }
}

#[test]
fn 購読_id_を読めない_neg_メッセージと_不正な_neg_close_には_notice_を返す() {
    use MessageErrorKind::{ExtraElement, InvalidSubscriptionId, MissingElement};
    for (message, kind) in [
        (r#"["NEG-OPEN"]"#, MissingElement),
        (r#"["NEG-OPEN",1,{},"61"]"#, InvalidSubscriptionId),
        (r#"["NEG-MSG",null,"61"]"#, InvalidSubscriptionId),
        (r#"["NEG-CLOSE"]"#, MissingElement),
        (r#"["NEG-CLOSE",""]"#, InvalidSubscriptionId),
        (r#"["NEG-CLOSE","s1","61"]"#, ExtraElement),
        (r#"["NEG-ERR","s1","x"]"#, MessageErrorKind::UnknownType),
    ] {
        assert_eq!(parse(message), Err((kind, ErrorReply::Notice)), "{message}");
    }
}

#[test]
fn negentropy_のメッセージの長さの上限を_16_進数の検証より先に確認する() {
    let limits = MessageLimits {
        max_sync_message_bytes: 3,
        ..MessageLimits::default()
    };
    for label in [r#"["NEG-OPEN","s1",{},"#, r#"["NEG-MSG","s1","#] {
        let parse = |hex: &str| parse_with(&format!("{label}\"{hex}\"]"), &limits);
        assert!(parse("616161").is_ok());
        assert_eq!(
            parse("6161z"),
            Err((MessageErrorKind::InvalidSyncMessage, neg_err("s1")))
        );
        for over in ["61616161", "6161616", "zzzzzzzz"] {
            assert_eq!(
                parse(over),
                Err((
                    MessageErrorKind::SyncMessageTooLong { max: 3 },
                    neg_err("s1")
                )),
                "{over}"
            );
        }
    }
}

#[test]
fn neg_メッセージの解析失敗への応答を組み立てる() {
    let reply = |message: &str| {
        let error = ClientMessage::parse_str(message, &MessageLimits::default()).unwrap_err();
        let mut out = Vec::new();
        error.write_reply(&mut out);
        String::from_utf8(out).unwrap()
    };
    assert_eq!(
        reply(r#"["NEG-MSG","a\"b","6"]"#),
        r#"["NEG-ERR","a\"b","invalid: Negentropy message must be a hex string"]"#
    );
    assert_eq!(
        reply(r##"["NEG-OPEN","s1",{"#emoji":["x"]},"61"]"##),
        r#"["NEG-ERR","s1","unsupported: filter contains unknown elements"]"#
    );
}

#[test]
fn リレーからの_neg_msg_と_neg_err() {
    assert_eq!(
        write(RelayMessage::NegMsg {
            subscription_id: "a\"b",
            message: &[0x61, 0, 0xab],
        }),
        r#"["NEG-MSG","a\"b","6100ab"]"#
    );
    let refused = |max_records| {
        write(RelayMessage::NegErr {
            subscription_id: "s1",
            message: "blocked: this query is too big",
            max_records,
        })
    };
    assert_eq!(
        refused(None),
        r#"["NEG-ERR","s1","blocked: this query is too big"]"#
    );
    let with_max: Value = serde_json::from_str(&refused(Some(500_000))).unwrap();
    assert_eq!(with_max[3], 500_000);
}
