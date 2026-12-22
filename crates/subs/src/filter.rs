use sabotenic_proto::Filter;

use crate::{
    kinds::Kinds,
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
    pub(crate) seen_generation: u64,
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
    pub(crate) generation: u64,
}

impl Compiled {
    pub(crate) fn new(terms: &mut Terms, id: u32, sub: u32, filter: &Filter) -> Self {
        let mut kinds = Kinds::new(filter.kinds.as_deref());
        let mut summary = kinds.summary();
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
            summary = !0;
            terms.intern_all(values.iter().map(|&kind| Key::Kind(kind)))
        } else {
            terms.intern_all(std::iter::once(Key::Any))
        };

        let mut place = |(term, slot): (u32, u32)| Place {
            term,
            pos: terms.post(
                term,
                Posting {
                    kinds: summary,
                    owner: Owner { filter: id, slot },
                },
            ),
        };
        let places = match *posted {
            [term] => Places::One(place((term, 0))),
            _ => Places::Many(posted.iter().copied().zip(0..).map(place).collect()),
        };

        let mut hold_all = |keys: &mut dyn Iterator<Item = Key>| {
            let ids = terms.intern_all(keys);
            ids.iter().for_each(|&id| terms.hold(id));
            ids
        };
        let authors = authors.map(|authors| hold_all(&mut authors.iter().map(Key::Author)));
        let tags: Box<[_]> = (filter.tags.iter().enumerate())
            .filter(|(index, _)| Some(*index) != posted_tag)
            .map(|(_, tag)| hold_all(&mut tag.values.iter().map(|value| Key::Tag(tag.name, value))))
            .collect();
        let rest =
            (authors.is_some() || !tags.is_empty()).then(|| Box::new(Rest { authors, tags }));

        Self {
            seen_generation: 0,
            since: filter.since.unwrap_or(0),
            until: filter.until.unwrap_or(u64::MAX),
            kinds_to_check: kinds,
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
    pub(crate) fn matches_rest(&self, probe: &Probe, terms: &Terms) -> bool {
        self.rest
            .as_ref()
            .is_none_or(|rest| rest.matches(probe, terms))
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        let places = match &self.places {
            Places::One(_) => 0,
            Places::Many(places) => size_of_val(&**places),
        };
        let rest = self.rest.as_ref().map_or(0, |rest| {
            size_of::<Rest>()
                + rest.authors.as_ref().map_or(0, |ids| size_of_val(&**ids))
                + size_of_val(&*rest.tags)
                + rest
                    .tags
                    .iter()
                    .map(|ids| size_of_val(&**ids))
                    .sum::<usize>()
        });
        self.kinds_to_check.heap_bytes() + places + rest
    }
}

impl Rest {
    fn matches(&self, probe: &Probe, terms: &Terms) -> bool {
        let author = self.authors.as_ref().is_none_or(|authors| {
            probe
                .author
                .is_some_and(|author| authors.binary_search(&author).is_ok())
        });
        author
            && self.tags.iter().all(|values| {
                if probe.tags.len() <= values.len() {
                    (probe.tags.iter()).any(|tag| values.binary_search(tag).is_ok())
                } else {
                    (values.iter()).any(|&value| terms.is_marked(value, probe.generation))
                }
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn フィルターの大きさは_88_バイト以下() {
        assert!(size_of::<Compiled>() <= 88, "{}", size_of::<Compiled>());
    }
}
