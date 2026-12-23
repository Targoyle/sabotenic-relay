use sabotenic_proto::Filter;

use crate::{
    memory::{ALLOCATION_OVERHEAD, allocated},
    terms::LONGEST_VALUE_INSIDE_TERM,
};

const WEIGHT_PER_VALUE: usize = 160;
const WEIGHT_PER_FILTER: usize = 256;
const WEIGHT_PER_SUB: usize = 128;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Size {
    pub(crate) values: usize,
    pub(crate) filters: u32,
    long_values: u32,
}

impl Size {
    pub(crate) fn of(filters: &[Filter]) -> Self {
        let mut size = Self::default();
        for filter in filters.iter().filter(|filter| !filter.is_empty_set()) {
            size.values += values_in(filter);
            size.filters = size.filters.saturating_add(1);
            for value in filter.tags.iter().flat_map(|tag| &tag.values) {
                if value.len() > LONGEST_VALUE_INSIDE_TERM {
                    let units = allocated(value.len()).div_ceil(ALLOCATION_OVERHEAD);
                    let units = u32::try_from(units).unwrap_or(u32::MAX);
                    size.long_values = size.long_values.saturating_add(units);
                }
            }
        }
        size
    }

    pub(crate) fn weight(&self) -> usize {
        let long_values = (self.long_values as usize).saturating_mul(ALLOCATION_OVERHEAD);
        (self.values.saturating_mul(WEIGHT_PER_VALUE))
            .saturating_add((self.filters as usize).saturating_mul(WEIGHT_PER_FILTER))
            .saturating_add(long_values)
            .saturating_add(WEIGHT_PER_SUB)
    }
}

pub fn count_values(filters: &[Filter]) -> usize {
    filters
        .iter()
        .filter(|filter| !filter.is_empty_set())
        .map(values_in)
        .sum()
}

pub fn estimate_memory(filters: &[Filter]) -> usize {
    Size::of(filters).weight()
}

fn values_in(filter: &Filter) -> usize {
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
