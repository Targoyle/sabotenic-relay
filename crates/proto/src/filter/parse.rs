use std::cell::Cell;
use std::fmt;

use serde::de::{self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::error::Category;

use super::{Filter, TagFilter};
use crate::de::{HexSeed, KindSeed, Slot, UintSeed};
use crate::hex;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterLimits {
    pub max_values: usize,
    pub max_search_bytes: Option<usize>,
}

impl Default for FilterLimits {
    fn default() -> Self {
        Self {
            max_values: 2_000,
            max_search_bytes: None,
        }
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
    Search,
    Tag(u8),
}

impl FilterField {
    pub(crate) fn of_key(key: &[u8]) -> Option<Self> {
        Some(match key {
            b"ids" => Self::Ids,
            b"authors" => Self::Authors,
            b"kinds" => Self::Kinds,
            b"since" => Self::Since,
            b"until" => Self::Until,
            b"limit" => Self::Limit,
            b"search" => Self::Search,
            [b'#', name] if name.is_ascii_alphabetic() => Self::Tag(*name),
            _ => return None,
        })
    }

    pub(crate) fn must_be_hex_32(tag_name: u8) -> bool {
        matches!(tag_name, b'e' | b'p')
    }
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
            Self::Search => "search",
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
    #[error("filters have more than {max} values in total")]
    TooManyTotalValues { max: usize },
    #[error("filter contains `search`")]
    SearchNotSupported,
    #[error("filter has a `search` longer than {max} bytes")]
    SearchTooLong { max: usize },
    #[error("filter contains unknown elements")]
    UnknownField,
}

impl FilterError {
    pub(crate) fn is_unsupported(self) -> bool {
        matches!(self, Self::SearchNotSupported | Self::UnknownField)
    }

    pub(crate) fn may_come_from_integer(self) -> bool {
        use FilterField::{Kinds, Limit, Since, Until};
        matches!(
            self,
            Self::InvalidJson | Self::InvalidField(Kinds | Since | Until | Limit)
        )
    }
}

impl Filter {
    pub fn from_json(json: &[u8], limits: &FilterLimits) -> Result<Self, FilterError> {
        let json = std::str::from_utf8(json).map_err(|_| FilterError::InvalidUtf8)?;
        Self::from_json_str(json, limits)
    }

    pub fn from_json_str(json: &str, limits: &FilterLimits) -> Result<Self, FilterError> {
        UintSeed::read_with_fallback(
            |uint| {
                let state = FilterState::default();
                let mut deserializer = serde_json::Deserializer::from_str(json);
                FilterSeed {
                    limits,
                    max_total_values: usize::MAX,
                    uint,
                    state: &state,
                }
                .deserialize(&mut deserializer)
                .and_then(|parsed| deserializer.end().map(|()| parsed))
                .map_err(|error| state.classify(&error))
            },
            |error| error.may_come_from_integer(),
        )
    }
}

#[derive(Default)]
pub(crate) struct FilterState {
    field: Slot<FilterField>,
    error: Slot<FilterError>,
    total_values: Cell<usize>,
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

struct KeySeed;

impl<'de> DeserializeSeed<'de> for KeySeed {
    type Value = Option<FilterField>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_identifier(self)
    }
}

impl Visitor<'_> for KeySeed {
    type Value = Option<FilterField>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a key")
    }

    fn visit_str<E: de::Error>(self, key: &str) -> Result<Self::Value, E> {
        Ok(FilterField::of_key(key.as_bytes()))
    }
}

pub(crate) struct FilterSeed<'a> {
    pub(crate) limits: &'a FilterLimits,
    pub(crate) max_total_values: usize,
    pub(crate) uint: UintSeed,
    pub(crate) state: &'a FilterState,
}

impl<'de> DeserializeSeed<'de> for FilterSeed<'_> {
    type Value = Filter;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Filter, D::Error> {
        self.state.field.clear();
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for FilterSeed<'_> {
    type Value = Filter;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a filter object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Filter, A::Error> {
        let state = self.state;
        let mut filter = Filter::default();

        while let Some(key) = map.next_key_seed(KeySeed)? {
            let Some(field) = key else {
                return Err(state.error.fail(FilterError::UnknownField));
            };
            state.field.set(field);
            let seen = match field {
                FilterField::Ids => filter.ids.is_some(),
                FilterField::Authors => filter.authors.is_some(),
                FilterField::Kinds => filter.kinds.is_some(),
                FilterField::Since => filter.since.is_some(),
                FilterField::Until => filter.until.is_some(),
                FilterField::Limit => filter.limit.is_some(),
                FilterField::Search => filter.search.is_some(),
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
                    filter.kinds =
                        Some(map.next_value_seed(self.list(field, KindSeed(self.uint)))?);
                }
                FilterField::Since => filter.since = Some(map.next_value_seed(self.uint)?),
                FilterField::Until => filter.until = Some(map.next_value_seed(self.uint)?),
                FilterField::Limit => filter.limit = Some(map.next_value_seed(self.uint)?),
                FilterField::Search => {
                    let Some(max) = self.limits.max_search_bytes else {
                        return Err(state.error.fail(FilterError::SearchNotSupported));
                    };
                    filter.search = Some(map.next_value_seed(SearchSeed { max, state })?);
                }
                FilterField::Tag(name) => {
                    let element = TagValueSeed {
                        must_be_hex_32: FilterField::must_be_hex_32(name),
                    };
                    let values = map.next_value_seed(self.list(field, element))?;
                    filter.tags.push(TagFilter { name, values });
                }
            }
        }
        Ok(filter)
    }
}

impl<'a> FilterSeed<'a> {
    fn list<S>(&self, field: FilterField, element: S) -> ListSeed<'a, S> {
        ListSeed {
            field,
            element,
            max: self.limits.max_values,
            max_total: self.max_total_values,
            state: self.state,
        }
    }
}

pub(crate) trait Sortable: Ord + Sized {
    fn sort(values: &mut [Self]) {
        values.sort_unstable();
    }
}

impl Sortable for u16 {}

impl Sortable for Vec<u8> {}

impl Sortable for [u8; 32] {
    fn sort(values: &mut [Self]) {
        values.sort_unstable_by(|a, b| {
            leading_bytes(a)
                .cmp(&leading_bytes(b))
                .then_with(|| a.cmp(b))
        });
    }
}

fn leading_bytes(&[a, b, c, d, e, f, g, h, ..]: &[u8; 32]) -> u64 {
    u64::from_be_bytes([a, b, c, d, e, f, g, h])
}

pub(crate) fn sorted_set<T: Sortable>(mut values: Vec<T>) -> Vec<T> {
    T::sort(&mut values);
    values.dedup();
    if values.capacity() / 2 > values.len() {
        values.shrink_to_fit();
    }
    values
}

struct ListSeed<'a, S> {
    field: FilterField,
    element: S,
    max: usize,
    max_total: usize,
    state: &'a FilterState,
}

impl<'de, S> DeserializeSeed<'de> for ListSeed<'_, S>
where
    S: DeserializeSeed<'de, Value: Sortable> + Copy,
{
    type Value = Vec<S::Value>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de, S> Visitor<'de> for ListSeed<'_, S>
where
    S: DeserializeSeed<'de, Value: Sortable> + Copy,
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
            let total = self.state.total_values.get();
            if total >= self.max_total {
                return Err(self.state.error.fail(FilterError::TooManyTotalValues {
                    max: self.max_total,
                }));
            }
            self.state.total_values.set(total + 1);
            values.push(value);
        }
        Ok(sorted_set(values))
    }
}

struct SearchSeed<'a> {
    max: usize,
    state: &'a FilterState,
}

impl<'de> DeserializeSeed<'de> for SearchSeed<'_> {
    type Value = String;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<String, D::Error> {
        deserializer.deserialize_str(self)
    }
}

impl Visitor<'_> for SearchSeed<'_> {
    type Value = String;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a string")
    }

    fn visit_str<E: de::Error>(self, text: &str) -> Result<String, E> {
        let max = self.max;
        if text.len() > max {
            return Err(self.state.error.fail(FilterError::SearchTooLong { max }));
        }
        Ok(text.to_owned())
    }
}

#[derive(Clone, Copy)]
struct TagValueSeed {
    must_be_hex_32: bool,
}

impl<'de> DeserializeSeed<'de> for TagValueSeed {
    type Value = Vec<u8>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Vec<u8>, D::Error> {
        deserializer.deserialize_str(self)
    }
}

impl Visitor<'_> for TagValueSeed {
    type Value = Vec<u8>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a string")
    }

    fn visit_str<E: de::Error>(self, text: &str) -> Result<Vec<u8>, E> {
        if self.must_be_hex_32 && hex::decode::<32>(text.as_bytes()).is_none() {
            return Err(E::custom("not lowercase hex"));
        }
        Ok(text.as_bytes().to_vec())
    }
}
