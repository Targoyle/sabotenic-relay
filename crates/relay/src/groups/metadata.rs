use std::collections::BTreeSet;

use sabotenic_proto::Event;
use serde::{Deserialize, Serialize};

use super::{GroupRefusal, tags};
use crate::config::Groups;

const SUPPORTED_KINDS: &str = "supported_kinds";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Metadata {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub picture: String,
    #[serde(default)]
    pub banner: String,
    #[serde(default)]
    pub about: String,
    pub is_private: bool,
    pub is_restricted: bool,
    pub is_hidden: bool,
    pub is_closed: bool,
    #[serde(default)]
    pub supported_kinds: Option<BTreeSet<u16>>,
}

impl Metadata {
    pub fn from_event(event: &Event, settings: &Groups) -> Result<Self, GroupRefusal> {
        if tags::has(event, "livekit") {
            return Err(GroupRefusal::LiveKit);
        }
        Ok(Self {
            name: tags::text(event, "name", settings.max_name_bytes)?,
            picture: tags::text(event, "picture", settings.max_url_bytes)?,
            banner: tags::text(event, "banner", settings.max_url_bytes)?,
            about: tags::text(event, "about", settings.max_about_bytes)?,
            is_private: tags::has(event, "private"),
            is_restricted: tags::has(event, "restricted"),
            is_hidden: tags::has(event, "hidden"),
            is_closed: tags::has(event, "closed"),
            supported_kinds: supported_kinds(event, settings.max_supported_kinds)?,
        })
    }

    pub fn supports(&self, kind: u16) -> bool {
        self.supported_kinds
            .as_ref()
            .is_none_or(|kinds| kinds.contains(&kind))
    }

    pub fn to_tags(&self) -> Vec<Vec<String>> {
        let texts = [
            ("name", &self.name),
            ("picture", &self.picture),
            ("banner", &self.banner),
            ("about", &self.about),
        ];
        let flags = [
            ("private", self.is_private),
            ("restricted", self.is_restricted),
            ("hidden", self.is_hidden),
            ("closed", self.is_closed),
        ];
        let texts = texts
            .into_iter()
            .filter(|(_, text)| !text.is_empty())
            .map(|(name, text)| vec![name.to_owned(), text.clone()]);
        let flags = flags
            .into_iter()
            .filter(|(_, is_set)| *is_set)
            .map(|(name, _)| vec![name.to_owned()]);
        let kinds = self.supported_kinds.iter().map(|kinds| {
            let kinds = kinds.iter().map(u16::to_string);
            std::iter::once(SUPPORTED_KINDS.to_owned())
                .chain(kinds)
                .collect()
        });
        texts.chain(flags).chain(kinds).collect()
    }
}

fn supported_kinds(event: &Event, max: usize) -> Result<Option<BTreeSet<u16>>, GroupRefusal> {
    let Some(texts) = tags::at_most_one(event, SUPPORTED_KINDS)? else {
        return Ok(None);
    };
    if texts.len() > max {
        return Err(GroupRefusal::TooMany {
            what: "supported kinds per group",
            max,
        });
    }
    let kinds: Option<_> = texts.iter().map(|text| tags::kind(text)).collect();
    match kinds {
        Some(kinds) => Ok(Some(kinds)),
        None => Err(GroupRefusal::MalformedTag {
            tag: SUPPORTED_KINDS,
        }),
    }
}
