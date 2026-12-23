use std::fmt;

use crate::{
    block::Block,
    error::{Error, SegmentError},
    grams::Gram,
    segment::{AllLists, Segment, SegmentList},
    steps::Steps,
    writer::SegmentWriter,
};

pub struct Merger<'a> {
    inputs: Vec<Input<'a>>,
    writer: Option<SegmentWriter>,
    phase: Phase,
    block: Block,
}

struct Input<'a> {
    segment: Segment<'a>,
    first_id: u64,
    kept: KeptDocs,
    lists: AllLists<'a>,
    current: Option<(Gram, SegmentList<'a>)>,
}

#[derive(Debug, Clone, Copy)]
enum Phase {
    Documents {
        input: usize,
        ordinal: u32,
    },
    FirstLists,
    NextGram,
    Lists {
        gram: Gram,
        input: usize,
        block: usize,
    },
    Done,
}

impl fmt::Debug for Merger<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Merger")
            .field("inputs", &self.inputs.len())
            .field("phase", &self.phase)
            .finish_non_exhaustive()
    }
}

impl<'a> Merger<'a> {
    pub fn new(segments: &[Segment<'a>]) -> Result<Self, Error> {
        let mut inputs: Vec<Input<'a>> = (segments.iter())
            .filter_map(|segment| {
                Some(Input {
                    first_id: segment.first_id()?,
                    segment: *segment,
                    kept: KeptDocs::default(),
                    lists: segment.all_lists(),
                    current: None,
                })
            })
            .collect();
        inputs.sort_unstable_by_key(|input| input.first_id);
        let overlaps = |pair: &[Input<'_>]| pair[0].segment.last_id() >= Some(pair[1].first_id);
        if inputs.windows(2).any(overlaps) {
            return Err(Error::OverlappingSources);
        }
        let documents: u64 = inputs.iter().map(|input| input.segment.len() as u64).sum();
        if u32::try_from(documents).is_err() {
            return Err(Error::TooManyDocuments);
        }
        Ok(Self {
            inputs,
            writer: None,
            phase: Phase::Documents {
                input: 0,
                ordinal: 0,
            },
            block: Block::empty(),
        })
    }

    pub fn advance(
        &mut self,
        steps: usize,
        mut is_kept: impl FnMut(u64) -> bool,
        out: &mut Vec<u8>,
    ) -> Result<bool, Error> {
        let mut writer = match self.writer.take() {
            Some(writer) => writer,
            None => SegmentWriter::start(out),
        };
        let mut steps = Steps::new(steps);
        let mut result = Ok(());
        while result.is_ok() && !matches!(self.phase, Phase::Done) {
            result = self.step(&mut writer, &mut is_kept, out);
            steps.spend(1);
            if !steps.are_left() {
                break;
            }
        }
        self.writer = Some(writer);
        result.map(|()| !matches!(self.phase, Phase::Done))
    }

    fn step(
        &mut self,
        writer: &mut SegmentWriter,
        is_kept: &mut impl FnMut(u64) -> bool,
        out: &mut Vec<u8>,
    ) -> Result<(), Error> {
        self.phase = match self.phase {
            Phase::Documents { input, ordinal } => {
                self.copy_document(input, ordinal, writer, is_kept, out)?
            }
            Phase::FirstLists => {
                writer.finish_ids(out);
                for input in &mut self.inputs {
                    input.read_next_list()?;
                }
                Phase::NextGram
            }
            Phase::NextGram => {
                let grams = self.inputs.iter().filter_map(Input::gram);
                match grams.min() {
                    Some(gram) => Phase::Lists {
                        gram,
                        input: 0,
                        block: 0,
                    },
                    None => {
                        writer.finish(out);
                        Phase::Done
                    }
                }
            }
            Phase::Lists { gram, input, block } => {
                self.copy_block(gram, input, block, writer, out)?
            }
            Phase::Done => Phase::Done,
        };
        Ok(())
    }

    fn copy_document(
        &mut self,
        n: usize,
        ordinal: u32,
        writer: &mut SegmentWriter,
        is_kept: &mut impl FnMut(u64) -> bool,
        out: &mut Vec<u8>,
    ) -> Result<Phase, Error> {
        let Some(input) = self.inputs.get_mut(n) else {
            return Ok(Phase::FirstLists);
        };
        if ordinal == 0 {
            input.kept.start_at(writer.id_count());
        }
        if ordinal as usize == input.segment.len() {
            return Ok(Phase::Documents {
                input: n + 1,
                ordinal: 0,
            });
        }
        let id = (input.segment.id(ordinal))
            .filter(|id| *id >= input.first_id && Some(*id) <= input.segment.last_id())
            .filter(|id| writer.last_id().is_none_or(|last| *id > last))
            .ok_or_else(|| input.broken(SegmentError::Corrupt("document id")))?;
        let is_kept = is_kept(id);
        input.kept.push(is_kept);
        if is_kept {
            writer.push_id(id, out);
        }
        Ok(Phase::Documents {
            input: n,
            ordinal: ordinal + 1,
        })
    }

    fn copy_block(
        &mut self,
        gram: Gram,
        n: usize,
        block: usize,
        writer: &mut SegmentWriter,
        out: &mut Vec<u8>,
    ) -> Result<Phase, Error> {
        let Some(input) = self.inputs.get_mut(n) else {
            writer.finish_list(gram, out);
            return Ok(Phase::NextGram);
        };
        let next_input = Phase::Lists {
            gram,
            input: n + 1,
            block: 0,
        };
        let Some((_, list)) = input.current.filter(|(found, _)| *found == gram) else {
            return Ok(next_input);
        };
        (list.load_block(block, &mut self.block)).map_err(|reason| input.broken(reason))?;
        for ordinal in self.block.values() {
            if let Some(ordinal) = input.kept.new_ordinal(*ordinal) {
                writer.push_ordinal(ordinal, out);
            }
        }
        if block + 1 < list.block_count() {
            return Ok(Phase::Lists {
                gram,
                input: n,
                block: block + 1,
            });
        }
        input.read_next_list()?;
        Ok(next_input)
    }
}

impl Input<'_> {
    fn gram(&self) -> Option<Gram> {
        self.current.map(|(gram, _)| gram)
    }

    fn broken(&self, reason: SegmentError) -> Error {
        Error::BrokenSegment {
            first_id: self.first_id,
            reason,
        }
    }

    fn read_next_list(&mut self) -> Result<(), Error> {
        self.current = (self.lists.next()).map_err(|reason| self.broken(reason))?;
        Ok(())
    }
}

#[derive(Default)]
struct KeptDocs {
    first: u32,
    len: u32,
    words: Vec<u64>,
    kept_before: Vec<u32>,
    kept: u32,
}

impl KeptDocs {
    fn start_at(&mut self, first: u32) {
        *self = Self {
            first,
            ..Self::default()
        };
    }

    fn push(&mut self, is_kept: bool) {
        let bit = self.len % 64;
        if bit == 0 {
            self.words.push(0);
            self.kept_before.push(self.kept);
        }
        if let Some(word) = self.words.last_mut().filter(|_| is_kept) {
            *word |= 1 << bit;
            self.kept += 1;
        }
        self.len += 1;
    }

    fn new_ordinal(&self, old: u32) -> Option<u32> {
        if self.kept == self.len {
            return Some(self.first + old);
        }
        let word = self.words.get(old as usize / 64)?;
        let bit = old % 64;
        if word >> bit & 1 == 0 {
            return None;
        }
        let before_in_word = (word & ((1 << bit) - 1)).count_ones();
        Some(self.first + self.kept_before.get(old as usize / 64)? + before_in_word)
    }
}
