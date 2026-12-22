use super::TagFilter;
use crate::event::EventView;

const FEW_VALUES: usize = 16;
const FEW_TAG_VALUES: usize = 32;
const FEW_CONDITIONS: usize = 4;

pub(super) fn contains_one<T: Ord>(values: &[T], wanted: &T) -> bool {
    values.len() > FEW_VALUES && values.binary_search(wanted).is_ok() || values.contains(wanted)
}

pub(super) fn all_conditions_met<E: EventView + ?Sized>(conditions: &[TagFilter], ev: &E) -> bool {
    if conditions.len() > FEW_CONDITIONS {
        return all_conditions_met_in_one_pass(conditions, ev);
    }
    conditions.iter().all(|condition| {
        let mut candidates = ev
            .indexed_tags()
            .filter_map(|(name, value)| (name == condition.name).then_some(value));
        match condition.values.as_slice() {
            [only] => candidates.any(|value| same_bytes(only, value)),
            few if few.len() <= FEW_TAG_VALUES => {
                candidates.any(|value| contains_in_turn(few, value))
            }
            many => {
                let mut many = ValueSet::new(many);
                candidates.any(|value| many.contains(value))
            }
        }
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
    NeverMissed(&'f [Vec<u8>]),
    OrderUnknown(&'f [Vec<u8>]),
    Sorted(&'f [Vec<u8>]),
    SortedCopy(Vec<&'f [u8]>),
}

impl<'f> ValueSet<'f> {
    fn new(values: &'f [Vec<u8>]) -> Self {
        if values.len() <= FEW_TAG_VALUES {
            Self::Few(values)
        } else {
            Self::NeverMissed(values)
        }
    }

    fn contains(&mut self, wanted: &[u8]) -> bool {
        match self {
            Self::Few(values) => contains_in_turn(values, wanted),
            Self::Sorted(values) => contains_sorted(values, wanted),
            Self::SortedCopy(values) => values.binary_search(&wanted).is_ok(),
            Self::NeverMissed(values) => {
                let values = *values;
                contains_sorted(values, wanted) || {
                    *self = Self::OrderUnknown(values);
                    contains_in_turn(values, wanted)
                }
            }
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

fn contains_in_turn(values: &[Vec<u8>], wanted: &[u8]) -> bool {
    values.iter().any(|value| same_bytes(value, wanted))
}

fn same_bytes(a: &[u8], b: &[u8]) -> bool {
    match (a.first_chunk::<8>(), b.first_chunk::<8>()) {
        (Some(a_start), Some(b_start)) => a.len() == b.len() && a_start == b_start && a == b,
        (None, None) => a.iter().eq(b),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use proptest::collection::vec;
    use proptest::prelude::*;

    use super::*;
    use crate::event::Event;

    fn value() -> impl Strategy<Value = Vec<u8>> {
        prop_oneof!["[a-d]{0,3}", "prefix--[a-d]{0,3}"].prop_map(String::into_bytes)
    }

    fn event(tags: &[(char, Vec<u8>)]) -> Event {
        Event {
            id: [0; 32],
            pubkey: [0; 32],
            created_at: 0,
            kind: 1,
            tags: tags
                .iter()
                .map(|(name, value)| {
                    vec![name.to_string(), String::from_utf8(value.clone()).unwrap()]
                })
                .collect(),
            content: String::new(),
            sig: [0; 64],
        }
    }

    proptest! {
        #[test]
        fn タグの条件は_境目の前後のどの値の数でも素朴な照合と一致する(
            pool in vec(value(), 2 * FEW_TAG_VALUES),
            conditions in vec((prop::char::range('a', 'c'), 0..FEW_TAG_VALUES), 1..=FEW_CONDITIONS + 2),
            tags in vec((prop::char::range('a', 'c'), value()), 0..12),
            sort in any::<bool>(),
        ) {
            let event = event(&tags);
            for count in 0..=pool.len() {
                let conditions: Vec<TagFilter> = conditions
                    .iter()
                    .map(|(name, start)| {
                        let mut values: Vec<_> =
                            pool.iter().cycle().skip(*start).take(count).cloned().collect();
                        if sort {
                            values.sort_unstable();
                        }
                        TagFilter { name: *name as u8, values }
                    })
                    .collect();
                for conditions in [&conditions[..1], &conditions[..]] {
                    let expected = conditions.iter().all(|condition| {
                        tags.iter().any(|(name, value)| {
                            *name as u8 == condition.name && condition.values.contains(value)
                        })
                    });
                    prop_assert_eq!(all_conditions_met(conditions, &event), expected, "{}", count);
                }
            }
        }

        #[test]
        fn 一つの値の照合は_境目の前後のどの値の数でも素朴な照合と一致する(
            pool in vec(0..100u16, 2 * FEW_VALUES),
            wanted in 0..100u16,
            sort in any::<bool>(),
        ) {
            for count in 0..=pool.len() {
                let mut values = pool[..count].to_vec();
                if sort {
                    values.sort_unstable();
                }
                let expected = pool[..count].contains(&wanted);
                prop_assert_eq!(contains_one(&values, &wanted), expected, "{}", count);
            }
        }
    }
}
