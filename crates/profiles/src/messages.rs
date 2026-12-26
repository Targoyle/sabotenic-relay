use std::fmt;

use sabotenic_proto::{Id, Pubkey, hex};
use serde::de::{Deserializer as _, Error as _, IgnoredAny, SeqAccess, Visitor};
use serde_json::json;
use serde_json::value::RawValue;

pub const SUBSCRIPTION: &str = "profiles";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Incoming<'a> {
    Event {
        subscription: String,
        event: &'a str,
    },
    EndOfStored {
        subscription: String,
    },
    Closed {
        subscription: String,
        reason: String,
    },
    Ok {
        event_id: Id,
        accepted: bool,
        reason: String,
    },
    Notice {
        text: String,
    },
    Auth,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the message is not a valid relay message")]
pub struct MalformedMessage;

pub fn parse(text: &str) -> Result<Incoming<'_>, MalformedMessage> {
    let mut deserializer = serde_json::Deserializer::from_str(text);
    let message = deserializer
        .deserialize_seq(IncomingVisitor)
        .map_err(|_| MalformedMessage)?;
    deserializer.end().map_err(|_| MalformedMessage)?;
    Ok(message)
}

struct IncomingVisitor;

impl<'de> Visitor<'de> for IncomingVisitor {
    type Value = Incoming<'de>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a relay message")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut elements: A) -> Result<Self::Value, A::Error> {
        let label: String = required(&mut elements)?;
        let message = match label.as_str() {
            "EVENT" => Incoming::Event {
                subscription: required(&mut elements)?,
                event: required::<&RawValue, A>(&mut elements)?.get(),
            },
            "EOSE" => Incoming::EndOfStored {
                subscription: required(&mut elements)?,
            },
            "CLOSED" => Incoming::Closed {
                subscription: required(&mut elements)?,
                reason: elements.next_element()?.unwrap_or_default(),
            },
            "OK" => Incoming::Ok {
                event_id: hex::decode(required::<String, A>(&mut elements)?.as_bytes())
                    .ok_or_else(|| A::Error::custom("invalid event id"))?,
                accepted: required(&mut elements)?,
                reason: elements.next_element()?.unwrap_or_default(),
            },
            "NOTICE" => Incoming::Notice {
                text: required(&mut elements)?,
            },
            "AUTH" => Incoming::Auth,
            _ => Incoming::Unknown,
        };
        while elements.next_element::<IgnoredAny>()?.is_some() {}
        Ok(message)
    }
}

fn required<'de, T, A>(elements: &mut A) -> Result<T, A::Error>
where
    T: serde::Deserialize<'de>,
    A: SeqAccess<'de>,
{
    elements
        .next_element()?
        .ok_or_else(|| A::Error::custom("the message is too short"))
}

pub fn request_for(authors: &[Pubkey]) -> String {
    let authors: Vec<String> = authors.iter().map(|author| hex::encode(author)).collect();
    json!(["REQ", SUBSCRIPTION, {"kinds": [0], "authors": authors}]).to_string()
}

pub fn end_of_request() -> String {
    json!(["CLOSE", SUBSCRIPTION]).to_string()
}

pub fn publication_of(event_json: &str) -> String {
    format!("[\"EVENT\",{event_json}]")
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use sabotenic_proto::{ClientMessage, Filter, MessageLimits, RelayMessage};

    use super::*;

    fn subscription() -> String {
        "a".to_owned()
    }

    #[test]
    fn 取り込み元とリレーからのメッセージを読む() {
        let id = "0b".repeat(32);
        for (text, expected) in [
            (
                r#" ["EVENT", "a", {"id": [1, "]"]} ] "#.to_owned(),
                Incoming::Event {
                    subscription: subscription(),
                    event: r#"{"id": [1, "]"]}"#,
                },
            ),
            (
                r#"["EOSE","a"]"#.to_owned(),
                Incoming::EndOfStored {
                    subscription: subscription(),
                },
            ),
            (
                r#"["EOSE","a",["finish"]]"#.to_owned(),
                Incoming::EndOfStored {
                    subscription: subscription(),
                },
            ),
            (
                r#"["CLOSED","a","error: \n x",null]"#.to_owned(),
                Incoming::Closed {
                    subscription: subscription(),
                    reason: "error: \n x".to_owned(),
                },
            ),
            (
                r#"["CLOSED","a"]"#.to_owned(),
                Incoming::Closed {
                    subscription: subscription(),
                    reason: String::new(),
                },
            ),
            (
                format!(r#"["OK","{id}",false,"rate-limited: x","1000"]"#),
                Incoming::Ok {
                    event_id: [0x0b; 32],
                    accepted: false,
                    reason: "rate-limited: x".to_owned(),
                },
            ),
            (
                format!(r#"["OK","{id}",true]"#),
                Incoming::Ok {
                    event_id: [0x0b; 32],
                    accepted: true,
                    reason: String::new(),
                },
            ),
            (
                r#"["NOTICE","hello"]"#.to_owned(),
                Incoming::Notice {
                    text: "hello".to_owned(),
                },
            ),
            (r#"["AUTH","challenge"]"#.to_owned(), Incoming::Auth),
            (r#"["COUNT","a",{"count":1}]"#.to_owned(), Incoming::Unknown),
        ] {
            assert_eq!(parse(&text), Ok(expected), "{text}");
        }
    }

    #[test]
    fn 壊れたメッセージはエラーにする() {
        let id = "0b".repeat(32);
        for text in [
            "",
            "[",
            "[]",
            "{}",
            "null",
            "\"EVENT\"",
            "[1]",
            "[\"EVENT\"]",
            "[\"EVENT\",\"a\"]",
            "[\"EVENT\",1,{}]",
            "[\"EVENT\",\"a\",{]",
            "[\"EVENT\",\"a\",{}",
            "[\"EVENT\",\"a\",{}]]",
            "[\"EOSE\"]",
            "[\"CLOSED\",\"a\",1]",
            "[\"NOTICE\"]",
            "[\"OK\",\"0b\",true,\"\"]",
            &format!("[\"OK\",\"{id}\",\"true\",\"\"]"),
            &format!("[\"OK\",\"{id}\"]"),
        ] {
            assert_eq!(parse(text), Err(MalformedMessage), "{text}");
        }
    }

    #[test]
    fn 深い入れ子でもスタックを使い切らない() {
        let deep = "[".repeat(300_000);
        assert_eq!(parse(&deep), Err(MalformedMessage));
        assert!(parse(&format!("[\"EVENT\",\"a\",{deep}")).is_err());
        let closed = format!("[\"X\",{deep}{}]", "]".repeat(300_000));
        assert_eq!(parse(&closed), Ok(Incoming::Unknown));
    }

    #[test]
    fn 問い合わせは_公開鍵を指定したプロフィールの_req_になる() {
        let authors = vec![[1; 32], [2; 32]];
        let text = request_for(&authors);
        let limits = MessageLimits::default();
        let ClientMessage::Req(request) = ClientMessage::parse(text.as_bytes(), &limits).unwrap()
        else {
            panic!("REQ になるはず: {text}");
        };
        assert_eq!(request.id.as_str(), SUBSCRIPTION);
        let expected = Filter {
            kinds: Some(vec![0]),
            authors: Some(authors),
            ..Filter::default()
        };
        assert_eq!(request.filters, vec![expected]);
        let text = end_of_request();
        let message = ClientMessage::parse(text.as_bytes(), &limits).unwrap();
        assert!(matches!(message, ClientMessage::Close(_)), "{text}");
    }

    proptest! {
        #[test]
        fn どのような文字列でも_panic_しない(text in any::<String>()) {
            let _ = parse(&text);
        }

        #[test]
        fn 種別の後にどのような_json_が続いても_panic_しない(
            label in prop::sample::select(vec!["EVENT", "EOSE", "CLOSED", "OK", "NOTICE", "AUTH"]),
            rest in "[\\[\\]{}\",:0-9a-z\\\\ ]{0,60}",
        ) {
            let _ = parse(&format!("[\"{label}\",{rest}"));
        }

        #[test]
        fn リレーが書いた応答を読める(
            event_id in any::<[u8; 32]>(),
            accepted in any::<bool>(),
            reason in any::<String>(),
        ) {
            let mut out = Vec::new();
            let message = reason.as_str();
            RelayMessage::Ok { event_id: &event_id, accepted, message, params: None }
                .write_to(&mut out);
            let text = String::from_utf8(out).unwrap();
            prop_assert_eq!(parse(&text), Ok(Incoming::Ok { event_id, accepted, reason }));
        }
    }
}
