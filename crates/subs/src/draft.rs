use crate::{
    filter::{Place, Places, PostedField, RestPart, Source, Values, heap_bytes_of_ids},
    memory::allocated,
    part::Part,
    postings::{Owner, Posting},
    steps::Steps,
    terms::Terms,
};

const IDS_SORTED_PER_STEP: usize = 16;

#[derive(Debug)]
pub(crate) struct Draft {
    pub(crate) sub: u32,
    unfinished: Option<Unfinished>,
    held: Vec<u32>,
}

#[derive(Debug)]
struct Unfinished {
    filter: u32,
    field: PostedField,
    stage: Stage,
    done: usize,
}

#[derive(Debug, Clone, Copy)]
enum Stage {
    HoldValuesToPost,
    Post,
    HoldValuesToCheck(RestPart),
}

impl Draft {
    pub(crate) fn new(sub: u32) -> Self {
        Self {
            sub,
            unfinished: None,
            held: Vec::new(),
        }
    }

    pub(crate) fn is_compiling(&self) -> bool {
        self.unfinished.is_some()
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        allocated(self.held.capacity() * size_of::<u32>())
    }

    pub(crate) fn into_unposted(self) -> Option<(u32, Vec<u32>)> {
        let Unfinished {
            filter,
            stage,
            done,
            ..
        } = self.unfinished?;
        let mut held = self.held;
        if matches!(stage, Stage::Post) {
            held.drain(..done);
        }
        Some((filter, held))
    }

    #[cfg(test)]
    pub(crate) fn unposted(&self) -> &[u32] {
        match &self.unfinished {
            Some(unfinished) if matches!(unfinished.stage, Stage::Post) => {
                &self.held[unfinished.done..]
            }
            _ => &self.held,
        }
    }

    pub(crate) fn compile_some<K: Copy + Eq>(
        &mut self,
        part: &mut Part<K>,
        source: Source,
        steps: &mut Steps,
    ) -> bool {
        let mut unfinished = self.unfinished.take().unwrap_or_else(|| {
            steps.spend(1);
            let (outline, field) = source.outline(self.sub);
            Unfinished {
                filter: part.add_filter(outline),
                field,
                stage: Stage::HoldValuesToPost,
                done: 0,
            }
        });
        let is_finished = self.finish(&mut unfinished, part, source, steps);
        if !is_finished {
            self.unfinished = Some(unfinished);
        }
        is_finished
    }

    fn finish<K>(
        &mut self,
        at: &mut Unfinished,
        part: &mut Part<K>,
        source: Source,
        steps: &mut Steps,
    ) -> bool {
        loop {
            match at.stage {
                Stage::HoldValuesToPost => {
                    let values = source.posted_values(at.field);
                    if !self.hold_some(&values, &mut at.done, &mut part.terms, steps) {
                        return false;
                    }
                    let places = Places::with_room_for(self.held.len());
                    part.heap_outside_slab += places.heap_bytes();
                    part.filters[at.filter].compiled.places = places;
                    at.stage = Stage::Post;
                }
                Stage::Post => {
                    if !self.post_some(at, part, steps) {
                        return false;
                    }
                    at.stage = Stage::HoldValuesToCheck(RestPart::Authors);
                }
                Stage::HoldValuesToCheck(from) => {
                    let Some(rest) = &mut part.filters[at.filter].compiled.rest else {
                        return true;
                    };
                    let Some((rest_part, slot)) = rest.first_part_from(from) else {
                        return true;
                    };
                    let values = source.values_to_check(at.field, rest_part);
                    if !self.hold_some(&values, &mut at.done, &mut part.terms, steps) {
                        return false;
                    }
                    *slot = self.held.as_slice().into();
                    part.heap_outside_slab += heap_bytes_of_ids(slot);
                    self.held.clear();
                    at.stage = Stage::HoldValuesToCheck(rest_part.following());
                }
            }
        }
    }

    fn hold_some(
        &mut self,
        values: &Values,
        done: &mut usize,
        terms: &mut Terms,
        steps: &mut Steps,
    ) -> bool {
        let count = steps.take(values.len().saturating_sub(*done));
        values.hold_some(*done..*done + count, terms, &mut self.held);
        *done += count;
        if *done < values.len() {
            return false;
        }
        *done = 0;
        steps.spend(self.held.len() / IDS_SORTED_PER_STEP);
        terms.sort_and_release_repeated(&mut self.held);
        true
    }

    fn post_some<K>(&mut self, at: &mut Unfinished, part: &mut Part<K>, steps: &mut Steps) -> bool {
        let filter = &mut part.filters[at.filter].compiled;
        let kinds = filter.kinds_summary();
        let count = steps.take(self.held.len() - at.done);
        let places = filter.places.as_mut_slice().iter_mut().zip(0..);
        for ((place, slot), &term) in (places.zip(&self.held)).skip(at.done).take(count) {
            let owner = Owner {
                filter: at.filter,
                slot,
            };
            let pos = (part.terms).turn_hold_into_posting(term, Posting { kinds, owner });
            *place = Place { term, pos };
        }
        at.done += count;
        if at.done < self.held.len() {
            return false;
        }
        at.done = 0;
        self.held.clear();
        true
    }
}
