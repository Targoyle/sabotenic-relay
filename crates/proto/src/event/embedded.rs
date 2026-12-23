use std::fmt;

use serde::de::{self, DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::value::RawValue;

use super::parse::KeySeed;
use super::{EventField, PROTECTED_TAG};

pub fn embeds_protected_event(content: &str) -> bool {
    serde_json::Deserializer::from_str(content)
        .deserialize_map(EmbeddedEvent)
        .unwrap_or(false)
}

fn has_protected_tag(tags: &str) -> bool {
    serde_json::Deserializer::from_str(tags)
        .deserialize_seq(EmbeddedTags)
        .unwrap_or(false)
}

struct EmbeddedEvent;

impl<'de> Visitor<'de> for EmbeddedEvent {
    type Value = bool;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an event object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<bool, A::Error> {
        let mut is_protected = false;
        while let Some(key) = map.next_key_seed(KeySeed)? {
            if key == Some(EventField::Tags) {
                is_protected |= has_protected_tag(map.next_value::<&RawValue>()?.get());
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(is_protected)
    }
}

struct EmbeddedTags;

impl<'de> Visitor<'de> for EmbeddedTags {
    type Value = bool;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an array of tags")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<bool, A::Error> {
        let mut is_protected = false;
        while let Some(protects) = seq.next_element_seed(EmbeddedTag)? {
            is_protected |= protects;
        }
        Ok(is_protected)
    }
}

struct EmbeddedTag;

impl<'de> DeserializeSeed<'de> for EmbeddedTag {
    type Value = bool;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<bool, D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for EmbeddedTag {
    type Value = bool;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an array of strings")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<bool, A::Error> {
        let protects = seq.next_element_seed(ProtectedName)?.unwrap_or(false);
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(protects)
    }
}

struct ProtectedName;

impl<'de> DeserializeSeed<'de> for ProtectedName {
    type Value = bool;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<bool, D::Error> {
        deserializer.deserialize_str(self)
    }
}

impl Visitor<'_> for ProtectedName {
    type Value = bool;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a tag name")
    }

    fn visit_str<E: de::Error>(self, name: &str) -> Result<bool, E> {
        Ok(name == PROTECTED_TAG)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 保護タグを持つイベントの_json_だけを検出する() {
        for content in [
            r#"{"tags":[["-"]]}"#,
            r#" { "kind" : 1 , "tags" : [ [ "-" ] ] , "content" : "x" } "#,
            r#"{"content":"{\"tags\":[]}","tags":[["t","x"],[],["-","extra"],["p"]],"sig":""}"#,
            r#"{"tags":[["\u002d"]]}"#,
            r#"{"t\u0061gs":[["-"]]}"#,
            r#"{"tags":null,"tags":[["-"]]}"#,
            r#"{"tags":[["-"]],"tags":[]}"#,
            r#"{"big":1e999,"nested":[{"tags":[]}],"tags":[["-"]]}"#,
        ] {
            assert!(embeds_protected_event(content), "{content}");
        }
        for content in [
            "",
            "リポスト",
            "null",
            "1",
            r#""-""#,
            r#"[["-"]]"#,
            r#"{"tags":[["-"]]"#,
            r#"{"tags":[]}"#,
            r#"{"tags":[["t","-"],["--"],[""],[]]}"#,
            r#"{"tags":["-"]}"#,
            r#"{"tags":{"-":["-"]}}"#,
            r#"{"content":"{\"tags\":[[\"-\"]]}","tags":[]}"#,
            r#"{"nested":{"tags":[["-"]]},"tags":[["t","x"]]}"#,
            r#"{"Tags":[["-"]]}"#,
        ] {
            assert!(!embeds_protected_event(content), "{content}");
        }
    }

    #[test]
    fn 深い入れ子や大量の要素があっても判定できる() {
        let deep = |open: &str, close: &str| open.repeat(200_000) + &close.repeat(200_000);
        for value in [
            deep("[", "]"),
            deep(r#"{"tags":["#, "]}"),
            format!("[{}[]]", "[],".repeat(200_000)),
        ] {
            let protected = format!(r#"{{"x":{value},"tags":[["-"]]}}"#);
            assert!(embeds_protected_event(&protected));
            let tag_element = format!(r#"{{"tags":[["-",{value}]]}}"#);
            assert!(embeds_protected_event(&tag_element));
            let unprotected = format!(r#"{{"x":{value},"tags":{value}}}"#);
            assert!(!embeds_protected_event(&unprotected));
        }
    }
}
