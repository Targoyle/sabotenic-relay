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
pub(crate) enum UintSeed {
    FromNumber,
    FromText,
}

impl UintSeed {
    pub(crate) fn read_with_fallback<T, E>(
        read: impl Fn(Self) -> Result<T, E>,
        depends_on_seed: impl FnOnce(&E) -> bool,
    ) -> Result<T, E> {
        read(Self::FromNumber).or_else(|error| {
            if depends_on_seed(&error) {
                read(Self::FromText)
            } else {
                Err(error)
            }
        })
    }
}

impl<'de> DeserializeSeed<'de> for UintSeed {
    type Value = u64;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<u64, D::Error> {
        match self {
            Self::FromNumber => deserializer.deserialize_u64(self),
            Self::FromText => {
                let raw = <&RawValue>::deserialize(deserializer)?;
                parse_decimal(raw.get())
                    .ok_or_else(|| de::Error::custom("not a non-negative integer"))
            }
        }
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
pub(crate) struct KindSeed(pub(crate) UintSeed);

impl<'de> DeserializeSeed<'de> for KindSeed {
    type Value = u16;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<u16, D::Error> {
        let value = self.0.deserialize(deserializer)?;
        u16::try_from(value).map_err(|_| de::Error::custom("kind out of range"))
    }
}
