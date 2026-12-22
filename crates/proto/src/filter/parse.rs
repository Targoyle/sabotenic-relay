use std::fmt;

use serde::de::{self, DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::error::Category;

use super::{Filter, TagFilter};
use crate::de::{HexSeed, KindSeed, Slot, UintSeed};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterLimits {
    pub max_values: usize,
}

impl Default for FilterLimits {
    fn default() -> Self {
        Self { max_values: 2_000 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FilterField {
    Ids,
    Authors,
    Kinds,
    Since,
    Until,
    Limit,
    Tag(u8),
}

impl fmt::Display for FilterField {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Ids => "ids",
            Self::Authors => "authors",
            Self::Kinds => "kinds",
            Self::Since => "since",
            Self::Until => "until",
            Self::Limit => "limit",
            Self::Tag(name) => return write!(f, "#{}", char::from(*name)),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum FilterError {
    #[error("filter is not valid UTF-8")]
    InvalidUtf8,
    #[error("filter is not valid JSON")]
    InvalidJson,
    #[error("filter is not a JSON object")]
    NotAnObject,
    #[error("filter has more than one `{0}`")]
    DuplicateField(FilterField),
    #[error("filter has an invalid `{0}`")]
    InvalidField(FilterField),
    #[error("filter has more than {max} values in `{field}`")]
    TooManyValues { field: FilterField, max: usize },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedFilter {
    pub filter: Filter,
    pub has_search: bool,
}

impl Filter {
    pub fn from_json(json: &[u8], limits: &FilterLimits) -> Result<ParsedFilter, FilterError> {
        let json = std::str::from_utf8(json).map_err(|_| FilterError::InvalidUtf8)?;
        Self::from_json_str(json, limits)
    }

    pub fn from_json_str(json: &str, limits: &FilterLimits) -> Result<ParsedFilter, FilterError> {
        let state = FilterState::default();
        let mut deserializer = serde_json::Deserializer::from_str(json);
        FilterSeed {
            limits,
            state: &state,
        }
        .deserialize(&mut deserializer)
        .and_then(|parsed| deserializer.end().map(|()| parsed))
        .map_err(|error| state.classify(&error))
    }
}

#[derive(Default)]
pub(crate) struct FilterState {
    field: Slot<FilterField>,
    error: Slot<FilterError>,
}

impl FilterState {
    pub(crate) fn classify(&self, error: &serde_json::Error) -> FilterError {
        if let Some(error) = self.error.take() {
            return error;
        }
        match (error.classify(), self.field.take()) {
            (Category::Data, Some(field)) => FilterError::InvalidField(field),
            (Category::Data, None) => FilterError::NotAnObject,
            _ => FilterError::InvalidJson,
        }
    }
}

enum Key {
    Field(FilterField),
    Search,
    Unknown,
}

struct KeySeed;

impl<'de> DeserializeSeed<'de> for KeySeed {
    type Value = Key;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Key, D::Error> {
        deserializer.deserialize_identifier(self)
    }
}

impl Visitor<'_> for KeySeed {
    type Value = Key;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a key")
    }

    fn visit_str<E: de::Error>(self, key: &str) -> Result<Key, E> {
        Ok(match key.as_bytes() {
            b"ids" => Key::Field(FilterField::Ids),
            b"authors" => Key::Field(FilterField::Authors),
            b"kinds" => Key::Field(FilterField::Kinds),
            b"since" => Key::Field(FilterField::Since),
            b"until" => Key::Field(FilterField::Until),
            b"limit" => Key::Field(FilterField::Limit),
            b"search" => Key::Search,
            [b'#', name] if name.is_ascii_alphabetic() => Key::Field(FilterField::Tag(*name)),
            _ => Key::Unknown,
        })
    }
}

pub(crate) struct FilterSeed<'a> {
    pub(crate) limits: &'a FilterLimits,
    pub(crate) state: &'a FilterState,
}

impl<'de> DeserializeSeed<'de> for FilterSeed<'_> {
    type Value = ParsedFilter;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<ParsedFilter, D::Error> {
        self.state.field.clear();
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for FilterSeed<'_> {
    type Value = ParsedFilter;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a filter object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<ParsedFilter, A::Error> {
        let state = self.state;
        let mut has_search = false;
        let mut filter = Filter::default();

        while let Some(key) = map.next_key_seed(KeySeed)? {
            let field = match key {
                Key::Field(field) => field,
                Key::Search | Key::Unknown => {
                    has_search |= matches!(key, Key::Search);
                    state.field.clear();
                    map.next_value::<IgnoredAny>()?;
                    continue;
                }
            };
            state.field.set(field);
            let seen = match field {
                FilterField::Ids => filter.ids.is_some(),
                FilterField::Authors => filter.authors.is_some(),
                FilterField::Kinds => filter.kinds.is_some(),
                FilterField::Since => filter.since.is_some(),
                FilterField::Until => filter.until.is_some(),
                FilterField::Limit => filter.limit.is_some(),
                FilterField::Tag(name) => filter.tags.iter().any(|tag| tag.name == name),
            };
            if seen {
                return Err(state.error.fail(FilterError::DuplicateField(field)));
            }
            match field {
                FilterField::Ids => {
                    filter.ids = Some(map.next_value_seed(self.list(field, HexSeed))?);
                }
                FilterField::Authors => {
                    filter.authors = Some(map.next_value_seed(self.list(field, HexSeed))?);
                }
                FilterField::Kinds => {
                    filter.kinds = Some(map.next_value_seed(self.list(field, KindSeed))?);
                }
                FilterField::Since => filter.since = Some(map.next_value_seed(UintSeed)?),
                FilterField::Until => filter.until = Some(map.next_value_seed(UintSeed)?),
                FilterField::Limit => filter.limit = Some(map.next_value_seed(UintSeed)?),
                FilterField::Tag(name) => {
                    let values = map.next_value_seed(self.list(field, BytesSeed))?;
                    filter.tags.push(TagFilter { name, values });
                }
            }
        }
        Ok(ParsedFilter { filter, has_search })
    }
}

impl<'a> FilterSeed<'a> {
    fn list<S>(&self, field: FilterField, element: S) -> ListSeed<'a, S> {
        ListSeed {
            field,
            element,
            max: self.limits.max_values,
            state: self.state,
        }
    }
}

struct ListSeed<'a, S> {
    field: FilterField,
    element: S,
    max: usize,
    state: &'a FilterState,
}

impl<'de, S> DeserializeSeed<'de> for ListSeed<'_, S>
where
    S: DeserializeSeed<'de, Value: Ord> + Copy,
{
    type Value = Vec<S::Value>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de, S> Visitor<'de> for ListSeed<'_, S>
where
    S: DeserializeSeed<'de, Value: Ord> + Copy,
{
    type Value = Vec<S::Value>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an array")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut values = Vec::new();
        while let Some(value) = seq.next_element_seed(self.element)? {
            if values.len() >= self.max {
                return Err(self.state.error.fail(FilterError::TooManyValues {
                    field: self.field,
                    max: self.max,
                }));
            }
            values.push(value);
        }
        values.sort_unstable();
        values.dedup();
        if values.capacity() / 2 > values.len() {
            values.shrink_to_fit();
        }
        Ok(values)
    }
}

#[derive(Clone, Copy)]
struct BytesSeed;

impl<'de> DeserializeSeed<'de> for BytesSeed {
    type Value = Vec<u8>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Vec<u8>, D::Error> {
        deserializer.deserialize_str(self)
    }
}

impl Visitor<'_> for BytesSeed {
    type Value = Vec<u8>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a string")
    }

    fn visit_str<E: de::Error>(self, text: &str) -> Result<Vec<u8>, E> {
        Ok(text.as_bytes().to_vec())
    }
}
