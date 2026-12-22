use std::cell::Cell;
use std::fmt;

use serde::de::{self, DeserializeSeed, Deserializer, Visitor};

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

#[derive(Clone, Copy)]
pub(crate) struct UintSeed;

impl<'de> DeserializeSeed<'de> for UintSeed {
    type Value = u64;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<u64, D::Error> {
        deserializer.deserialize_u64(self)
    }
}

impl Visitor<'_> for UintSeed {
    type Value = u64;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a non-negative integer")
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<u64, E> {
        Ok(value)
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
