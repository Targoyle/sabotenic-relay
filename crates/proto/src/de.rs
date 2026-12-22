use std::cell::Cell;
use std::fmt;

use serde::Deserialize;
use serde::de::{self, DeserializeSeed, Deserializer, Visitor};
use serde_json::value::RawValue;

pub(crate) struct Slot<T>(Cell<Option<T>>);

impl<T> Default for Slot<T> {
    fn default() -> Self {
        Self(Cell::new(None))
    }
}

impl<T> Slot<T> {
    pub(crate) fn set(&self, value: T) {
        self.0.set(Some(value));
    }

    pub(crate) fn clear(&self) {
        self.0.set(None);
    }

    pub(crate) fn take(&self) -> Option<T> {
        self.0.take()
    }

    pub(crate) fn fail<E: de::Error>(&self, value: T) -> E {
        self.set(value);
        E::custom("sabotenic")
    }
}

#[derive(Clone, Copy)]
pub(crate) struct HexSeed<const N: usize>;

impl<'de, const N: usize> DeserializeSeed<'de> for HexSeed<N> {
    type Value = [u8; N];

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_str(self)
    }
}

impl<const N: usize> Visitor<'_> for HexSeed<N> {
    type Value = [u8; N];

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} lowercase hex characters", N * 2)
    }

    fn visit_str<E: de::Error>(self, text: &str) -> Result<Self::Value, E> {
        crate::hex::decode(text.as_bytes()).ok_or_else(|| E::custom("not lowercase hex"))
    }
}

pub(crate) fn parse_decimal(text: &str) -> Option<u64> {
    let all_digits = text.bytes().all(|byte| byte.is_ascii_digit());
    all_digits.then(|| text.parse().ok()).flatten()
}

#[derive(Clone, Copy)]
pub(crate) struct UintSeed;

impl<'de> DeserializeSeed<'de> for UintSeed {
    type Value = u64;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<u64, D::Error> {
        let raw = <&RawValue>::deserialize(deserializer)?;
        parse_decimal(raw.get()).ok_or_else(|| de::Error::custom("not a non-negative integer"))
    }
}

#[derive(Clone, Copy)]
pub(crate) struct KindSeed;

impl<'de> DeserializeSeed<'de> for KindSeed {
    type Value = u16;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<u16, D::Error> {
        let value = UintSeed.deserialize(deserializer)?;
        u16::try_from(value).map_err(|_| de::Error::custom("kind out of range"))
    }
}
