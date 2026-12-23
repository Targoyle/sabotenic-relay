use sabotenic_proto::{Event, Id, Pubkey, hex};

use super::{GroupRefusal, tags};

const EVENT_TAG: &str = "e";
const ADDRESS_TAG: &str = "a";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pin {
    Event(Id),
    Address(String),
}

impl Pin {
    pub fn list(
        event: &Event,
        max_pins: usize,
        max_address_bytes: usize,
    ) -> Result<Vec<Self>, GroupRefusal> {
        Self::from_tags(&event.tags, max_pins, max_address_bytes)
    }

    pub fn from_tags(
        tags: &[Vec<String>],
        max_pins: usize,
        max_address_bytes: usize,
    ) -> Result<Vec<Self>, GroupRefusal> {
        let mut pins = Vec::new();
        for tag in tags {
            let Some(pin) = Self::from_tag(tag, max_address_bytes)? else {
                continue;
            };
            if pins.contains(&pin) {
                return Err(GroupRefusal::RepeatedPin);
            }
            if pins.len() >= max_pins {
                return Err(GroupRefusal::TooMany {
                    what: "pins per group",
                    max: max_pins,
                });
            }
            pins.push(pin);
        }
        Ok(pins)
    }

    fn from_tag(tag: &[String], max_address_bytes: usize) -> Result<Option<Self>, GroupRefusal> {
        let name = tag.first().map(String::as_str);
        let value = tag.get(1).map(String::as_str).unwrap_or_default();
        match name {
            Some(EVENT_TAG) => match hex::decode(value.as_bytes()) {
                Some(id) => Ok(Some(Self::Event(id))),
                None => Err(GroupRefusal::MalformedTag { tag: EVENT_TAG }),
            },
            Some(ADDRESS_TAG) if value.len() > max_address_bytes => Err(GroupRefusal::LongTag {
                tag: ADDRESS_TAG,
                max_bytes: max_address_bytes,
            }),
            Some(ADDRESS_TAG) if !is_address(value) => {
                Err(GroupRefusal::MalformedTag { tag: ADDRESS_TAG })
            }
            Some(ADDRESS_TAG) => Ok(Some(Self::Address(value.to_owned()))),
            _ => Ok(None),
        }
    }

    pub fn to_tag(&self) -> Vec<String> {
        match self {
            Self::Event(id) => vec![EVENT_TAG.to_owned(), hex::encode(id)],
            Self::Address(address) => vec![ADDRESS_TAG.to_owned(), address.clone()],
        }
    }
}

fn is_address(text: &str) -> bool {
    let mut parts = text.splitn(3, ':');
    let kind = parts.next().and_then(tags::kind);
    let pubkey: Option<Pubkey> = parts.next().and_then(|text| hex::decode(text.as_bytes()));
    kind.is_some() && pubkey.is_some() && parts.next().is_some()
}
