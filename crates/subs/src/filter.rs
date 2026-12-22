use sabotenic_proto::Filter;

use crate::{
    cost::count_step,
    kinds::Kinds,
    marks::Marks,
    memory::allocated,
    postings::{Owner, Posting},
    slab::NIL,
    terms::{Key, Terms},
};

#[derive(Debug, Clone, Copy)]
pub(crate) struct Place {
    pub(crate) term: u32,
    pub(crate) pos: u32,
}

#[derive(Debug)]
pub(crate) enum Places {
    One(Place),
    Many(Box<[Place]>),
}

impl Places {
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
struct Rest {
    authors: Option<Box<[u32]>>,
    tags: Box<[Box<[u32]>]>,
}

#[derive(Debug)]
pub(crate) struct Compiled {
    since: u64,
    until: u64,
    kinds_to_check: Kinds,
    pub(crate) places: Places,
    rest: Option<Box<Rest>>,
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

pub fn count_values(filters: &[Filter]) -> usize {
    filters.iter().map(values_in).sum()
}

fn values_in(filter: &Filter) -> usize {
    if filter.is_empty_set() {
        return 0;
    }
    let listed = filter.ids.as_ref().map_or(0, Vec::len)
        + filter.authors.as_ref().map_or(0, Vec::len)
        + filter.kinds.as_ref().map_or(0, Vec::len)
        + filter
            .tags
            .iter()
            .map(|tag| tag.values.len())
            .sum::<usize>();
    listed.max(1)
}

impl Compiled {
    pub(crate) fn new(terms: &mut Terms, id: u32, sub: u32, filter: &Filter) -> Self {
        let mut kinds = Kinds::new(filter.kinds.as_deref());
        let mut authors = filter.authors.as_deref();
        let mut posted_tag = None;

        let posted = if let Some(ids) = &filter.ids {
            terms.intern_all(ids.iter().map(Key::Id))
        } else if let Some(authors) = authors.take() {
            terms.intern_all(authors.iter().map(Key::Author))
        } else if let Some((index, tag)) =
            (filter.tags.iter().enumerate()).min_by_key(|(_, tag)| tag.values.len())
        {
            posted_tag = Some(index);
            terms.intern_all(tag.values.iter().map(|value| Key::Tag(tag.name, value)))
        } else if let Some(values) = &filter.kinds {
            kinds = Kinds::Any;
            terms.intern_all(values.iter().map(|&kind| Key::Kind(kind)))
        } else {
            terms.intern_all(std::iter::once(Key::Any))
        };

        let places = post_all(terms, &posted, id, kinds.summary());
        let mut hold = |keys: &mut dyn Iterator<Item = Key>| {
            let ids = terms.intern_all(keys);
            hold_all(terms, ids)
        };
        let authors = authors.map(|authors| hold(&mut authors.iter().map(Key::Author)));
        let tags: Box<[_]> = (filter.tags.iter().enumerate())
            .filter(|(index, _)| Some(*index) != posted_tag)
            .map(|(_, tag)| hold(&mut tag.values.iter().map(|value| Key::Tag(tag.name, value))))
            .collect();
        let rest =
            (authors.is_some() || !tags.is_empty()).then(|| Box::new(Rest { authors, tags }));

        Self {
            since: filter.since.unwrap_or(0),
            until: filter.until.unwrap_or(u64::MAX),
            kinds_to_check: kinds,
            places,
            rest,
            sub,
            next_in_sub: NIL,
        }
    }

    pub(crate) fn copy_to(&self, to: &mut Terms, from: &Terms, id: u32, sub: u32) -> Self {
        let posted = to.adopt_all(from, self.places.as_slice().iter().map(|place| place.term));
        let places = post_all(to, &posted, id, self.kinds_to_check.summary());
        let mut hold = |ids: &[u32]| {
            let ids = to.adopt_all(from, ids.iter().copied());
            hold_all(to, ids)
        };
        let rest = self.rest.as_ref().map(|rest| {
            Box::new(Rest {
                authors: rest.authors.as_deref().map(&mut hold),
                tags: rest.tags.iter().map(|ids| hold(ids)).collect(),
            })
        });
        Self {
            since: self.since,
            until: self.until,
            kinds_to_check: self.kinds_to_check.clone(),
            places,
            rest,
            sub,
            next_in_sub: NIL,
        }
    }

    pub(crate) fn release_rest(&self, terms: &mut Terms) {
        for &id in self.rest_ids() {
            terms.release(id);
        }
    }

    pub(crate) fn rest_ids(&self) -> impl Iterator<Item = &u32> {
        self.rest.iter().flat_map(|rest| {
            rest.authors
                .iter()
                .flatten()
                .chain(rest.tags.iter().flatten())
        })
    }

    #[inline]
    pub(crate) fn matches_scalars(&self, probe: &Probe) -> bool {
        self.since <= probe.created_at
            && probe.created_at <= self.until
            && self.kinds_to_check.contains(probe.kind)
    }

    #[inline]
    pub(crate) fn matches_rest(&self, probe: &Probe) -> bool {
        self.rest.as_ref().is_none_or(|rest| rest.matches(probe))
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        let places = match &self.places {
            Places::One(_) => 0,
            Places::Many(places) => allocated(size_of_val(&**places)),
        };
        let rest = self.rest.as_ref().map_or(0, |rest| rest.heap_bytes());
        self.kinds_to_check.heap_bytes() + places + rest
    }
}

fn post_all(terms: &mut Terms, posted: &[u32], filter: u32, kinds: u32) -> Places {
    let mut place = |(term, slot): (u32, u32)| Place {
        term,
        pos: terms.post(
            term,
            Posting {
                kinds,
                owner: Owner { filter, slot },
            },
        ),
    };
    match *posted {
        [term] => Places::One(place((term, 0))),
        _ => Places::Many(posted.iter().copied().zip(0..).map(place).collect()),
    }
}

fn hold_all(terms: &mut Terms, ids: Box<[u32]>) -> Box<[u32]> {
    ids.iter().for_each(|&id| terms.hold(id));
    ids
}

impl Rest {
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
        let ids = |ids: &[u32]| allocated(size_of_val(ids));
        allocated(size_of::<Self>())
            + self.authors.as_deref().map_or(0, ids)
            + allocated(size_of_val(&*self.tags))
            + self.tags.iter().map(|values| ids(values)).sum::<usize>()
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
