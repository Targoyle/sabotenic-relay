use std::fmt;

use serde::de::{self, DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::error::Category;

use super::{Event, Id};
use crate::de::{HexSeed, KindSeed, Slot, UintSeed};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventLimits {
    pub max_bytes: usize,
    pub max_tags: usize,
    pub max_tag_elements: usize,
    pub max_total_tag_elements: usize,
}

impl Default for EventLimits {
    fn default() -> Self {
        Self {
            max_bytes: 128 * 1024,
            max_tags: 2_000,
            max_tag_elements: 256,
            max_total_tag_elements: 16_000,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EventField {
    Id,
    Pubkey,
    CreatedAt,
    Kind,
    Tags,
    Content,
    Sig,
}

impl EventField {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Id => "id",
            Self::Pubkey => "pubkey",
            Self::CreatedAt => "created_at",
            Self::Kind => "kind",
            Self::Tags => "tags",
            Self::Content => "content",
            Self::Sig => "sig",
        }
    }
}

impl fmt::Display for EventField {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EventError {
    #[error("event is larger than {max} bytes")]
    TooLarge { max: usize },
    #[error("event is not valid UTF-8")]
    InvalidUtf8,
    #[error("event is not valid JSON")]
    InvalidJson,
    #[error("event is not a JSON object")]
    NotAnObject,
    #[error("event has no `{0}`")]
    MissingField(EventField),
    #[error("event has more than one `{0}`")]
    DuplicateField(EventField),
    #[error("event has an invalid `{0}`")]
    InvalidField(EventField),
    #[error("event has a tag without elements")]
    EmptyTag,
    #[error("event has more than {max} tags")]
    TooManyTags { max: usize },
    #[error("event has a tag with more than {max} elements")]
    TooManyTagElements { max: usize },
    #[error("event has more than {max} tag elements in total")]
    TooManyTotalTagElements { max: usize },
}

impl Event {
    pub fn from_json(json: &[u8], limits: &EventLimits) -> Result<Self, EventError> {
        check_size(json.len(), limits)?;
        let json = std::str::from_utf8(json).map_err(|_| EventError::InvalidUtf8)?;
        Self::from_json_str(json, limits)
    }

    pub fn from_json_str(json: &str, limits: &EventLimits) -> Result<Self, EventError> {
        check_size(json.len(), limits)?;
        UintSeed::read_with_fallback(
            |uint| {
                let state = State::default();
                let mut deserializer = serde_json::Deserializer::from_str(json);
                deserializer
                    .deserialize_map(EventVisitor {
                        limits,
                        uint,
                        state: &state,
                    })
                    .and_then(|event| deserializer.end().map(|()| event))
                    .map_err(|error| state.classify(&error))
            },
            |error| {
                use EventError::{InvalidField, InvalidJson};
                use EventField::{CreatedAt, Kind};
                matches!(error, InvalidJson | InvalidField(CreatedAt | Kind))
            },
        )
    }
}

fn check_size(len: usize, limits: &EventLimits) -> Result<(), EventError> {
    if len > limits.max_bytes {
        return Err(EventError::TooLarge {
            max: limits.max_bytes,
        });
    }
    Ok(())
}

pub(crate) fn salvage_id(json: &str) -> Option<Id> {
    struct Salvage<'a>(&'a Slot<Id>);

    impl<'de> Visitor<'de> for Salvage<'_> {
        type Value = ();

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("an event object")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
            while let Some(key) = map.next_key_seed(KeySeed)? {
                if key == Some(EventField::Id) {
                    let id = map.next_value_seed(HexSeed::<32>)?;
                    return Err(self.0.fail(id));
                }
                map.next_value::<IgnoredAny>()?;
            }
            Ok(())
        }
    }

    let id = Slot::default();
    let _ = serde_json::Deserializer::from_str(json).deserialize_map(Salvage(&id));
    id.take()
}

#[derive(Default)]
struct State {
    field: Slot<EventField>,
    error: Slot<EventError>,
}

impl State {
    fn classify(&self, error: &serde_json::Error) -> EventError {
        if let Some(error) = self.error.take() {
            return error;
        }
        match (error.classify(), self.field.take()) {
            (Category::Data, Some(field)) => EventError::InvalidField(field),
            (Category::Data, None) => EventError::NotAnObject,
            _ => EventError::InvalidJson,
        }
    }

    fn require<T, E: de::Error>(&self, value: Option<T>, field: EventField) -> Result<T, E> {
        value.ok_or_else(|| self.error.fail(EventError::MissingField(field)))
    }
}

pub(super) struct KeySeed;

impl<'de> DeserializeSeed<'de> for KeySeed {
    type Value = Option<EventField>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_identifier(self)
    }
}

impl Visitor<'_> for KeySeed {
    type Value = Option<EventField>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a key")
    }

    fn visit_str<E: de::Error>(self, key: &str) -> Result<Self::Value, E> {
        Ok(match key {
            "id" => Some(EventField::Id),
            "pubkey" => Some(EventField::Pubkey),
            "created_at" => Some(EventField::CreatedAt),
            "kind" => Some(EventField::Kind),
            "tags" => Some(EventField::Tags),
            "content" => Some(EventField::Content),
            "sig" => Some(EventField::Sig),
            _ => None,
        })
    }
}

struct EventVisitor<'a> {
    limits: &'a EventLimits,
    uint: UintSeed,
    state: &'a State,
}

impl<'de> Visitor<'de> for EventVisitor<'_> {
    type Value = Event;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an event object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Event, A::Error> {
        let state = self.state;
        let mut id = None;
        let mut pubkey = None;
        let mut created_at = None;
        let mut kind = None;
        let mut tags = None;
        let mut content = None;
        let mut sig = None;

        while let Some(key) = map.next_key_seed(KeySeed)? {
            let Some(field) = key else {
                state.field.clear();
                map.next_value::<IgnoredAny>()?;
                continue;
            };
            state.field.set(field);
            let seen = match field {
                EventField::Id => id.is_some(),
                EventField::Pubkey => pubkey.is_some(),
                EventField::CreatedAt => created_at.is_some(),
                EventField::Kind => kind.is_some(),
                EventField::Tags => tags.is_some(),
                EventField::Content => content.is_some(),
                EventField::Sig => sig.is_some(),
            };
            if seen {
                return Err(state.error.fail(EventError::DuplicateField(field)));
            }
            match field {
                EventField::Id => id = Some(map.next_value_seed(HexSeed)?),
                EventField::Pubkey => pubkey = Some(map.next_value_seed(HexSeed)?),
                EventField::CreatedAt => created_at = Some(map.next_value_seed(self.uint)?),
                EventField::Kind => kind = Some(map.next_value_seed(KindSeed(self.uint))?),
                EventField::Tags => {
                    tags = Some(map.next_value_seed(TagsSeed {
                        limits: self.limits,
                        state,
                    })?);
                }
                EventField::Content => content = Some(map.next_value::<String>()?),
                EventField::Sig => sig = Some(map.next_value_seed(HexSeed)?),
            }
        }

        Ok(Event {
            id: state.require(id, EventField::Id)?,
            pubkey: state.require(pubkey, EventField::Pubkey)?,
            created_at: state.require(created_at, EventField::CreatedAt)?,
            kind: state.require(kind, EventField::Kind)?,
            tags: state.require(tags, EventField::Tags)?,
            content: state.require(content, EventField::Content)?,
            sig: state.require(sig, EventField::Sig)?,
        })
    }
}

struct TagsSeed<'a> {
    limits: &'a EventLimits,
    state: &'a State,
}

impl<'de> DeserializeSeed<'de> for TagsSeed<'_> {
    type Value = Vec<Vec<String>>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for TagsSeed<'_> {
    type Value = Vec<Vec<String>>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an array of tags")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let max = self.limits.max_tags;
        let mut tags = Vec::new();
        let mut elements_before = 0;
        while let Some(tag) = seq.next_element_seed(TagSeed {
            limits: self.limits,
            state: self.state,
            elements_before,
        })? {
            if tags.len() >= max {
                return Err(self.state.error.fail(EventError::TooManyTags { max }));
            }
            elements_before += tag.len();
            tags.push(tag);
        }
        Ok(tags)
    }
}

struct TagSeed<'a> {
    limits: &'a EventLimits,
    state: &'a State,
    elements_before: usize,
}

impl<'de> DeserializeSeed<'de> for TagSeed<'_> {
    type Value = Vec<String>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for TagSeed<'_> {
    type Value = Vec<String>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an array of strings")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let max = self.limits.max_tag_elements;
        let max_total = self.limits.max_total_tag_elements;
        let mut tag = Vec::new();
        while let Some(element) = seq.next_element::<String>()? {
            if tag.len() >= max {
                return Err(self
                    .state
                    .error
                    .fail(EventError::TooManyTagElements { max }));
            }
            if self.elements_before + tag.len() >= max_total {
                return Err(self
                    .state
                    .error
                    .fail(EventError::TooManyTotalTagElements { max: max_total }));
            }
            tag.push(element);
        }
        if tag.is_empty() {
            return Err(self.state.error.fail(EventError::EmptyTag));
        }
        Ok(tag)
    }
}
