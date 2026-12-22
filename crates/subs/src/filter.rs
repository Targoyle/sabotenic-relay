use std::ops::Range;

use sabotenic_proto::{Filter, Id, Pubkey};

use crate::{
    cost::count_step,
    kinds::Kinds,
    marks::Marks,
    memory::allocated,
    slab::NIL,
    terms::{Key, Terms},
};

#[derive(Debug, Clone, Copy)]
pub(crate) struct Place {
    pub(crate) term: u32,
    pub(crate) pos: u32,
}

impl Place {
    const NOWHERE: Self = Self { term: NIL, pos: 0 };

    pub(crate) fn is_posted(self) -> bool {
        self.term != NIL
    }
}

#[derive(Debug)]
pub(crate) enum Places {
    One(Place),
    Many(Box<[Place]>),
}

impl Default for Places {
    fn default() -> Self {
        Self::One(Place::NOWHERE)
    }
}

impl Places {
    pub(crate) fn with_room_for(count: usize) -> Self {
        match count {
            1 => Self::default(),
            _ => Self::Many(vec![Place::NOWHERE; count].into_boxed_slice()),
        }
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        match self {
            Self::One(_) => 0,
            Self::Many(places) => allocated(size_of_val(&**places)),
        }
    }

    pub(crate) fn as_slice(&self) -> &[Place] {
        match self {
            Self::One(place) => std::slice::from_ref(place),
            Self::Many(places) => places,
        }
    }

    pub(crate) fn as_mut_slice(&mut self) -> &mut [Place] {
        match self {
            Self::One(place) => std::slice::from_mut(place),
            Self::Many(places) => places,
        }
    }
}

#[derive(Debug)]
pub(crate) struct Rest {
    authors: Option<Box<[u32]>>,
    tags: Box<[Box<[u32]>]>,
}

#[derive(Debug)]
pub(crate) struct Compiled {
    since: u64,
    until: u64,
    kinds_to_check: Kinds,
    pub(crate) places: Places,
    pub(crate) rest: Option<Box<Rest>>,
    pub(crate) sub: u32,
    pub(crate) next_in_sub: u32,
}

pub(crate) struct Probe<'a> {
    pub(crate) created_at: u64,
    pub(crate) kind: u16,
    pub(crate) author: Option<u32>,
    pub(crate) tags: &'a [u32],
    pub(crate) marks: &'a Marks,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum PostedField {
    Ids,
    Authors,
    Tag(usize),
    Kinds,
    Any,
}

impl PostedField {
    fn most_selective_of(filter: &Filter) -> Self {
        if filter.ids.is_some() {
            Self::Ids
        } else if filter.authors.is_some() {
            Self::Authors
        } else if let Some((index, _)) =
            (filter.tags.iter().enumerate()).min_by_key(|(_, tag)| tag.values.len())
        {
            Self::Tag(index)
        } else if filter.kinds.is_some() {
            Self::Kinds
        } else {
            Self::Any
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Source<'a> {
    New(&'a Filter),
    Moved(&'a Compiled, &'a Terms),
}

pub(crate) enum Values<'a> {
    Ids(&'a [Id]),
    Authors(&'a [Pubkey]),
    Tag(u8, &'a [Vec<u8>]),
    Kinds(&'a [u16]),
    Any,
    Posted(&'a Terms, &'a [Place]),
    Held(&'a Terms, &'a [u32]),
}

impl<'a> Source<'a> {
    pub(crate) fn outline(&self, sub: u32) -> (Compiled, PostedField) {
        let (since, until, kinds_to_check, has_authors, tags, field) = match self {
            Self::New(filter) => {
                let field = PostedField::most_selective_of(filter);
                let kinds = match field {
                    PostedField::Kinds => None,
                    _ => filter.kinds.as_deref(),
                };
                (
                    filter.since.unwrap_or(0),
                    filter.until.unwrap_or(u64::MAX),
                    Kinds::new(kinds),
                    filter.authors.is_some() && !matches!(field, PostedField::Authors),
                    filter.tags.len() - usize::from(matches!(field, PostedField::Tag(_))),
                    field,
                )
            }
            Self::Moved(filter, _) => (
                filter.since,
                filter.until,
                filter.kinds_to_check.clone(),
                (filter.rest.as_ref()).is_some_and(|rest| rest.authors.is_some()),
                filter.rest.as_ref().map_or(0, |rest| rest.tags.len()),
                PostedField::Any,
            ),
        };
        let rest = (has_authors || tags > 0).then(|| {
            Box::new(Rest {
                authors: has_authors.then(Box::default),
                tags: std::iter::repeat_with(Box::default).take(tags).collect(),
            })
        });
        let outline = Compiled {
            since,
            until,
            kinds_to_check,
            places: Places::default(),
            rest,
            sub,
            next_in_sub: NIL,
        };
        (outline, field)
    }

    pub(crate) fn posted_values(&self, field: PostedField) -> Values<'a> {
        match (*self, field) {
            (Self::Moved(filter, terms), _) => Values::Posted(terms, filter.places.as_slice()),
            (Self::New(filter), PostedField::Ids) => {
                Values::Ids(filter.ids.as_deref().unwrap_or_default())
            }
            (Self::New(filter), PostedField::Authors) => {
                Values::Authors(filter.authors.as_deref().unwrap_or_default())
            }
            (Self::New(filter), PostedField::Tag(index)) => tag_values(filter, index),
            (Self::New(filter), PostedField::Kinds) => {
                Values::Kinds(filter.kinds.as_deref().unwrap_or_default())
            }
            (Self::New(_), PostedField::Any) => Values::Any,
        }
    }

    pub(crate) fn values_to_check(&self, field: PostedField, part: RestPart) -> Values<'a> {
        match (*self, part) {
            (Self::Moved(filter, terms), part) => {
                let ids = filter.rest.as_ref().and_then(|rest| rest.part(part));
                Values::Held(terms, ids.unwrap_or_default())
            }
            (Self::New(filter), RestPart::Authors) => {
                Values::Authors(filter.authors.as_deref().unwrap_or_default())
            }
            (Self::New(filter), RestPart::Tag(index)) => match field {
                PostedField::Tag(posted) if index >= posted => tag_values(filter, index + 1),
                _ => tag_values(filter, index),
            },
        }
    }
}

fn tag_values(filter: &Filter, index: usize) -> Values<'_> {
    match filter.tags.get(index) {
        Some(tag) => Values::Tag(tag.name, &tag.values),
        None => Values::Tag(0, &[]),
    }
}

impl Values<'_> {
    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Ids(ids) => ids.len(),
            Self::Authors(authors) => authors.len(),
            Self::Tag(_, values) => values.len(),
            Self::Kinds(kinds) => kinds.len(),
            Self::Any => 1,
            Self::Posted(_, places) => places.len(),
            Self::Held(_, ids) => ids.len(),
        }
    }

    pub(crate) fn hold_some(&self, range: Range<usize>, terms: &mut Terms, held: &mut Vec<u32>) {
        fn within<T>(items: &[T], range: Range<usize>) -> impl Iterator<Item = &T> {
            items.get(range).into_iter().flatten()
        }
        match *self {
            Self::Ids(ids) => {
                held.extend(within(ids, range).map(|id| terms.hold(Key::Id(id))));
            }
            Self::Authors(authors) => {
                held.extend(within(authors, range).map(|author| terms.hold(Key::Author(author))));
            }
            Self::Tag(name, values) => {
                held.extend(within(values, range).map(|value| terms.hold(Key::Tag(name, value))));
            }
            Self::Kinds(kinds) => {
                held.extend(within(kinds, range).map(|&kind| terms.hold(Key::Kind(kind))));
            }
            Self::Any => held.extend(range.map(|_| terms.hold(Key::Any))),
            Self::Posted(from, places) => {
                let places = within(places, range);
                held.extend(places.map(|place| terms.hold_same_as(from, place.term)));
            }
            Self::Held(from, ids) => {
                held.extend(within(ids, range).map(|&id| terms.hold_same_as(from, id)));
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum RestPart {
    Authors,
    Tag(usize),
}

impl RestPart {
    pub(crate) fn following(self) -> Self {
        match self {
            Self::Authors => Self::Tag(0),
            Self::Tag(index) => Self::Tag(index + 1),
        }
    }
}

impl Compiled {
    pub(crate) fn kinds_summary(&self) -> u32 {
        self.kinds_to_check.summary()
    }

    pub(crate) fn hand_over_to_rest(&mut self, ids: Vec<u32>) {
        if ids.is_empty() {
            return;
        }
        let rest = self.rest.get_or_insert_with(|| {
            Box::new(Rest {
                authors: None,
                tags: Box::default(),
            })
        });
        let mut tags = std::mem::take(&mut rest.tags).into_vec();
        tags.push(ids.into_boxed_slice());
        rest.tags = tags.into_boxed_slice();
    }

    #[inline]
    pub(crate) fn matches_time(&self, probe: &Probe) -> bool {
        (self.since <= probe.created_at) & (probe.created_at <= self.until)
    }

    #[inline]
    pub(crate) fn matches_kind(&self, probe: &Probe) -> bool {
        self.kinds_to_check.contains(probe.kind)
    }

    #[inline]
    pub(crate) fn matches_rest(&self, probe: &Probe) -> bool {
        self.rest.as_ref().is_none_or(|rest| rest.matches(probe))
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        let rest = self.rest.as_ref().map_or(0, |rest| rest.heap_bytes());
        self.kinds_to_check.heap_bytes() + self.places.heap_bytes() + rest
    }
}

pub(crate) fn heap_bytes_of_ids(ids: &[u32]) -> usize {
    allocated(size_of_val(ids))
}

impl Rest {
    fn part(&self, part: RestPart) -> Option<&[u32]> {
        match part {
            RestPart::Authors => self.authors.as_deref(),
            RestPart::Tag(index) => self.tags.get(index).map(|ids| &**ids),
        }
    }

    pub(crate) fn first_part_from(
        &mut self,
        from: RestPart,
    ) -> Option<(RestPart, &mut Box<[u32]>)> {
        match (from, &mut self.authors) {
            (RestPart::Authors, Some(authors)) => Some((RestPart::Authors, authors)),
            (RestPart::Authors, None) => Some((RestPart::Tag(0), self.tags.first_mut()?)),
            (RestPart::Tag(index), _) => Some((from, self.tags.get_mut(index)?)),
        }
    }

    pub(crate) fn ids(&self) -> impl Iterator<Item = &u32> {
        (self.authors.iter().flatten()).chain(self.tags.iter().flatten())
    }

    pub(crate) fn len(&self) -> usize {
        self.authors.as_deref().map_or(0, <[u32]>::len)
            + self.tags.iter().map(|ids| ids.len()).sum::<usize>()
    }

    fn matches(&self, probe: &Probe) -> bool {
        let author = self.authors.as_ref().is_none_or(|authors| {
            probe
                .author
                .is_some_and(|author| sorted_contains(authors, author))
        });
        author
            && self
                .tags
                .iter()
                .all(|values| shares_a_value(values, probe.tags, probe.marks))
    }

    fn heap_bytes(&self) -> usize {
        allocated(size_of::<Self>())
            + self.authors.as_deref().map_or(0, heap_bytes_of_ids)
            + allocated(size_of_val(&*self.tags))
            + (self.tags.iter())
                .map(|ids| heap_bytes_of_ids(ids))
                .sum::<usize>()
    }
}

fn sorted_contains(sorted: &[u32], wanted: u32) -> bool {
    sorted
        .binary_search_by(|id| {
            count_step();
            id.cmp(&wanted)
        })
        .is_ok()
}

fn shares_a_value(sorted: &[u32], event_tags: &[u32], event_marks: &Marks) -> bool {
    let steps_per_search = (usize::BITS - sorted.len().leading_zeros()) as usize + 1;
    if event_tags.len().saturating_mul(steps_per_search) < sorted.len() {
        event_tags.iter().any(|&tag| sorted_contains(sorted, tag))
    } else {
        sorted.iter().any(|&value| {
            count_step();
            event_marks.contains(value)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn フィルターの大きさは_80_バイト以下() {
        assert!(size_of::<Compiled>() <= 80, "{}", size_of::<Compiled>());
    }
}
