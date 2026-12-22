use super::TagFilter;
use crate::event::EventView;

const FEW_VALUES: usize = 16;
const FEW_CONDITIONS: usize = 4;

pub(super) fn contains_one<T: Ord>(values: &[T], wanted: &T) -> bool {
    values.len() > FEW_VALUES && values.binary_search(wanted).is_ok() || values.contains(wanted)
}

pub(super) fn all_conditions_met<E: EventView + ?Sized>(conditions: &[TagFilter], ev: &E) -> bool {
    if conditions.len() > FEW_CONDITIONS {
        return all_conditions_met_in_one_pass(conditions, ev);
    }
    conditions.iter().all(|condition| {
        let mut values = ValueSet::new(&condition.values);
        ev.indexed_tags()
            .any(|(name, value)| name == condition.name && values.contains(value))
    })
}

fn all_conditions_met_in_one_pass<E: EventView + ?Sized>(conditions: &[TagFilter], ev: &E) -> bool {
    struct Pending<'f> {
        name: u8,
        values: ValueSet<'f>,
        met: bool,
    }

    let mut by_name: Vec<Pending<'_>> = conditions
        .iter()
        .map(|condition| Pending {
            name: condition.name,
            values: ValueSet::new(&condition.values),
            met: false,
        })
        .collect();
    by_name.sort_unstable_by_key(|pending| pending.name);
    let mut unmet = by_name.len();

    for (name, value) in ev.indexed_tags() {
        let start = by_name.partition_point(|pending| pending.name < name);
        for pending in by_name
            .iter_mut()
            .skip(start)
            .take_while(|pending| pending.name == name)
            .filter(|pending| !pending.met)
        {
            if pending.values.contains(value) {
                pending.met = true;
                unmet -= 1;
            }
        }
        if unmet == 0 {
            return true;
        }
    }
    false
}

enum ValueSet<'f> {
    Few(&'f [Vec<u8>]),
    OrderUnknown(&'f [Vec<u8>]),
    Sorted(&'f [Vec<u8>]),
    SortedCopy(Vec<&'f [u8]>),
}

impl<'f> ValueSet<'f> {
    fn new(values: &'f [Vec<u8>]) -> Self {
        if values.len() <= FEW_VALUES {
            Self::Few(values)
        } else {
            Self::OrderUnknown(values)
        }
    }

    fn contains(&mut self, wanted: &[u8]) -> bool {
        match self {
            Self::Few(values) => values.iter().any(|value| value == wanted),
            Self::Sorted(values) => contains_sorted(values, wanted),
            Self::SortedCopy(values) => values.binary_search(&wanted).is_ok(),
            Self::OrderUnknown(values) => {
                let values = *values;
                if contains_sorted(values, wanted) {
                    return true;
                }
                if values.is_sorted() {
                    *self = Self::Sorted(values);
                    return false;
                }
                let mut sorted: Vec<&[u8]> = values.iter().map(Vec::as_slice).collect();
                sorted.sort_unstable();
                let found = sorted.binary_search(&wanted).is_ok();
                *self = Self::SortedCopy(sorted);
                found
            }
        }
    }
}

fn contains_sorted(values: &[Vec<u8>], wanted: &[u8]) -> bool {
    values
        .binary_search_by(|value| value.as_slice().cmp(wanted))
        .is_ok()
}
