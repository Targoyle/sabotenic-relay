use sabotenic_proto::{Event, Pubkey, hex};

use super::GroupRefusal;

const MOST_PREVIOUS: usize = 50;
const PREVIOUS: &str = "previous";

pub fn all<'a>(event: &'a Event, name: &str) -> impl Iterator<Item = &'a [String]> {
    event
        .tags
        .iter()
        .filter_map(move |tag| match tag.split_first() {
            Some((first, values)) if first == name => Some(values),
            _ => None,
        })
}

pub fn has(event: &Event, name: &str) -> bool {
    all(event, name).next().is_some()
}

pub fn at_most_one<'a>(
    event: &'a Event,
    tag: &'static str,
) -> Result<Option<&'a [String]>, GroupRefusal> {
    let mut found = all(event, tag);
    let first = found.next();
    match found.next() {
        Some(_) => Err(GroupRefusal::RepeatedTag { tag }),
        None => Ok(first),
    }
}

pub fn value<'a>(event: &'a Event, tag: &'static str) -> Result<Option<&'a str>, GroupRefusal> {
    let values = at_most_one(event, tag)?;
    Ok(values.and_then(<[String]>::first).map(String::as_str))
}

pub fn required<'a>(event: &'a Event, tag: &'static str) -> Result<&'a str, GroupRefusal> {
    value(event, tag)?
        .filter(|value| !value.is_empty())
        .ok_or(GroupRefusal::MissingTag { tag })
}

pub fn text(event: &Event, tag: &'static str, max_bytes: usize) -> Result<String, GroupRefusal> {
    let text = value(event, tag)?.unwrap_or_default();
    if text.len() > max_bytes {
        return Err(GroupRefusal::LongTag { tag, max_bytes });
    }
    Ok(text.to_owned())
}

pub fn group_id<'a>(event: &'a Event, tag: &'static str) -> Result<Option<&'a str>, GroupRefusal> {
    match has(event, tag) {
        true => required(event, tag).map(Some),
        false => Ok(None),
    }
}

pub fn user(event: &Event) -> Result<(Pubkey, &[String]), GroupRefusal> {
    let tag = "p";
    let values = at_most_one(event, tag)?;
    let (pubkey, roles) = values
        .and_then(<[String]>::split_first)
        .ok_or(GroupRefusal::MissingTag { tag })?;
    let pubkey = hex::decode(pubkey.as_bytes()).ok_or(GroupRefusal::MalformedTag { tag })?;
    Ok((pubkey, roles))
}

pub fn kind(text: &str) -> Option<u16> {
    text.parse()
        .ok()
        .filter(|kind: &u16| kind.to_string() == text)
}

pub fn previous(event: &Event) -> Result<Vec<[u8; 4]>, GroupRefusal> {
    let references: Vec<_> = all(event, PREVIOUS)
        .flatten()
        .take(MOST_PREVIOUS + 1)
        .map(|reference| hex::decode(reference.as_bytes()))
        .collect();
    if references.len() > MOST_PREVIOUS {
        return Err(GroupRefusal::TooMany {
            what: "references to previous events",
            max: MOST_PREVIOUS,
        });
    }
    let references: Option<Vec<_>> = references.into_iter().collect();
    references.ok_or(GroupRefusal::MalformedTag { tag: PREVIOUS })
}
