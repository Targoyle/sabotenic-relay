use crate::{
    cost::count_copies,
    memory::{allocated, reserve_half_more},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Posting {
    pub(crate) kinds: u32,
    pub(crate) owner: Owner,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Owner {
    pub(crate) filter: u32,
    pub(crate) slot: u32,
}

#[derive(Debug, Default)]
pub(crate) enum Postings {
    #[default]
    Empty,
    One(Posting),
    Many(Box<Run>),
    Runs(Box<Runs>),
}

#[derive(Debug)]
pub(crate) struct Run {
    kinds: Vec<u32>,
    owners: Vec<Owner>,
}

#[derive(Debug)]
pub(crate) struct Runs {
    runs: Vec<Run>,
}

pub(crate) const CHUNK: usize = 16;
const MIN_CAPACITY: usize = 4;
const RUN: usize = 4096;

impl Postings {
    pub(crate) fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }

    pub(crate) fn push(&mut self, posting: Posting, heap_bytes: &mut usize) -> u32 {
        match self {
            Self::Empty => {
                *self = Self::One(posting);
                0
            }
            Self::One(first) => {
                let mut run = Run::with_capacity(MIN_CAPACITY);
                run.push(*first);
                run.push(posting);
                *heap_bytes += allocated(size_of::<Run>()) + run.heap_bytes();
                *self = Self::Many(Box::new(run));
                1
            }
            Self::Many(run) if run.len() < RUN => {
                *heap_bytes -= run.heap_bytes();
                run.push(posting);
                *heap_bytes += run.heap_bytes();
                (run.len() - 1) as u32
            }
            Self::Many(_) => {
                if let Self::Many(run) = std::mem::take(self) {
                    *heap_bytes -= allocated(size_of::<Run>());
                    let runs = Runs { runs: vec![*run] };
                    *heap_bytes += runs.directory_bytes();
                    *self = Self::Runs(Box::new(runs));
                }
                self.push(posting, heap_bytes)
            }
            Self::Runs(runs) => runs.push(posting, heap_bytes),
        }
    }

    pub(crate) fn swap_remove(&mut self, pos: u32, heap_bytes: &mut usize) -> Option<Owner> {
        let pos = pos as usize;
        match self {
            Self::Empty | Self::One(_) => {
                debug_assert!(pos == 0 && !self.is_empty());
                *self = Self::Empty;
                None
            }
            Self::Many(run) => {
                *heap_bytes -= run.heap_bytes();
                run.kinds.swap_remove(pos);
                run.owners.swap_remove(pos);
                let moved = run.owners.get(pos).copied();
                if let ([kinds], [owner]) = (&run.kinds[..], &run.owners[..]) {
                    *heap_bytes -= allocated(size_of::<Run>());
                    *self = Self::One(Posting {
                        kinds: *kinds,
                        owner: *owner,
                    });
                } else {
                    run.shrink_if_sparse();
                    *heap_bytes += run.heap_bytes();
                }
                moved
            }
            Self::Runs(runs) => {
                let moved = runs.swap_remove(pos, heap_bytes);
                if runs.runs.len() == 1
                    && let Some(run) = runs.runs.pop()
                {
                    *heap_bytes -= runs.directory_bytes();
                    *heap_bytes += allocated(size_of::<Run>());
                    *self = Self::Many(Box::new(run));
                }
                moved
            }
        }
    }

    #[inline]
    pub(crate) fn for_each(&self, bit: u32, mut visit: impl FnMut(u32)) {
        self.for_each_chunk(bit, |kinds, owners| {
            for (kinds, owner) in kinds.iter().zip(owners) {
                if kinds & bit != 0 {
                    visit(owner.filter);
                }
            }
        });
    }

    #[inline]
    pub(crate) fn for_each_chunk(&self, bit: u32, mut visit: impl FnMut(&[u32], &[Owner])) {
        match self {
            Self::Empty => {}
            Self::One(posting) => visit(&[posting.kinds], &[posting.owner]),
            Self::Many(run) => run.for_each_chunk(bit, &mut visit),
            Self::Runs(runs) => {
                for run in &runs.runs {
                    run.for_each_chunk(bit, &mut visit);
                }
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn heap_bytes(&self) -> usize {
        match self {
            Self::Empty | Self::One(_) => 0,
            Self::Many(run) => allocated(size_of::<Run>()) + run.heap_bytes(),
            Self::Runs(runs) => {
                runs.directory_bytes() + runs.runs.iter().map(Run::heap_bytes).sum::<usize>()
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Empty => 0,
            Self::One(_) => 1,
            Self::Many(run) => run.len(),
            Self::Runs(runs) => runs.runs.iter().map(Run::len).sum(),
        }
    }

    #[cfg(test)]
    pub(crate) fn get(&self, pos: u32) -> Option<Posting> {
        let pos = pos as usize;
        match self {
            Self::Empty => None,
            Self::One(posting) => (pos == 0).then_some(*posting),
            Self::Many(run) => run.get(pos),
            Self::Runs(runs) => runs.runs.get(pos / RUN)?.get(pos % RUN),
        }
    }
}

impl Run {
    fn with_capacity(capacity: usize) -> Self {
        Self {
            kinds: Vec::with_capacity(capacity),
            owners: Vec::with_capacity(capacity),
        }
    }

    fn len(&self) -> usize {
        self.owners.len()
    }

    fn push(&mut self, posting: Posting) {
        reserve_half_more(&mut self.kinds, MIN_CAPACITY, RUN);
        reserve_half_more(&mut self.owners, MIN_CAPACITY, RUN);
        self.kinds.push(posting.kinds);
        self.owners.push(posting.owner);
    }

    fn pop(&mut self) -> Option<Posting> {
        Some(Posting {
            kinds: self.kinds.pop()?,
            owner: self.owners.pop()?,
        })
    }

    fn set(&mut self, at: usize, posting: Posting) {
        if let (Some(kinds), Some(owner)) = (self.kinds.get_mut(at), self.owners.get_mut(at)) {
            (*kinds, *owner) = (posting.kinds, posting.owner);
        }
    }

    fn shrink_if_sparse(&mut self) {
        if self.len() < self.owners.capacity() / 4 {
            count_copies(self.len());
            self.kinds.shrink_to(self.len() * 2);
            self.owners.shrink_to(self.len() * 2);
        }
    }

    #[inline]
    fn for_each_chunk(&self, bit: u32, visit: &mut impl FnMut(&[u32], &[Owner])) {
        let (kinds, last_kinds) = self.kinds.as_chunks::<CHUNK>();
        let (owners, last_owners) = self.owners.as_chunks::<CHUNK>();
        for (kinds, owners) in kinds.iter().zip(owners) {
            if kinds.iter().fold(0, |all, k| all | k) & bit != 0 {
                visit(kinds, owners);
            }
        }
        visit(last_kinds, last_owners);
    }

    fn heap_bytes(&self) -> usize {
        allocated(self.kinds.capacity() * size_of::<u32>())
            + allocated(self.owners.capacity() * size_of::<Owner>())
    }

    #[cfg(test)]
    fn get(&self, at: usize) -> Option<Posting> {
        Some(Posting {
            kinds: *self.kinds.get(at)?,
            owner: *self.owners.get(at)?,
        })
    }
}

impl Runs {
    fn push(&mut self, posting: Posting, heap_bytes: &mut usize) -> u32 {
        if self.runs.last().is_none_or(|last| last.len() == RUN) {
            *heap_bytes -= self.directory_bytes();
            let run = Run::with_capacity(RUN / 2);
            *heap_bytes += run.heap_bytes();
            self.runs.push(run);
            *heap_bytes += self.directory_bytes();
        }
        let full_runs = self.runs.len() - 1;
        let last = &mut self.runs[full_runs];
        *heap_bytes -= last.heap_bytes();
        last.push(posting);
        *heap_bytes += last.heap_bytes();
        (full_runs * RUN + last.len() - 1) as u32
    }

    fn swap_remove(&mut self, pos: usize, heap_bytes: &mut usize) -> Option<Owner> {
        let last = self.runs.last_mut()?;
        let bytes = last.heap_bytes();
        let posting = last.pop()?;
        if last.len() == 0 {
            *heap_bytes -= bytes;
            self.runs.pop();
        }
        let len = self.runs.last().map_or(0, Run::len) + (self.runs.len() - 1) * RUN;
        if pos == len {
            return None;
        }
        self.runs.get_mut(pos / RUN)?.set(pos % RUN, posting);
        Some(posting.owner)
    }

    fn directory_bytes(&self) -> usize {
        allocated(size_of::<Self>()) + allocated(self.runs.capacity() * size_of::<Run>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn posting(n: u32) -> Posting {
        Posting {
            kinds: 1 << (n % 32),
            owner: Owner { filter: n, slot: 0 },
        }
    }

    #[derive(Default)]
    struct Compared {
        postings: Postings,
        heap_bytes: usize,
        model: Vec<u32>,
    }

    impl Compared {
        fn push(&mut self, n: u32) {
            let pos = self.postings.push(posting(n), &mut self.heap_bytes);
            assert_eq!(pos as usize, self.model.len());
            self.model.push(n);
            assert_eq!(self.heap_bytes, self.postings.heap_bytes());
        }

        fn swap_remove(&mut self, pos: usize) {
            let moved = (self.postings).swap_remove(pos as u32, &mut self.heap_bytes);
            self.model.swap_remove(pos);
            assert_eq!(
                moved.map(|owner| owner.filter),
                self.model.get(pos).copied()
            );
            assert_eq!(self.heap_bytes, self.postings.heap_bytes());
        }

        fn check(&self) {
            assert_eq!(self.postings.len(), self.model.len());
            for (pos, n) in (0..).zip(&self.model) {
                assert_eq!(self.postings.get(pos), Some(posting(*n)));
            }
            for bit in [0, 1 << 3, !0] {
                let mut found = Vec::new();
                self.postings.for_each(bit, |filter| found.push(filter));
                let wanted = (self.model.iter()).filter(|&&n| posting(n).kinds & bit != 0);
                assert!(found.iter().eq(wanted));
            }
        }
    }

    #[test]
    fn 要約ビットが一致するもののみ返す() {
        let mut compared = Compared::default();
        for n in 0..100 {
            compared.push(n);
            compared.check();
        }
        let mut found = Vec::new();
        (compared.postings).for_each(1 << 3, |filter| found.push(filter));
        assert_eq!(found, [3, 35, 67, 99]);
    }

    #[test]
    fn 削除すると末尾要素が移動しメモリも減少する() {
        let mut compared = Compared::default();
        (0..1000).for_each(|n| compared.push(n));
        let peak = compared.heap_bytes;
        compared.swap_remove(0);
        compared.swap_remove(998);
        while compared.model.len() > 10 {
            compared.swap_remove(0);
        }
        compared.check();
        assert!(compared.heap_bytes < peak / 20);
        while compared.model.len() > 1 {
            compared.swap_remove(0);
        }
        assert!(matches!(compared.postings, Postings::One(_)));
        assert_eq!(compared.heap_bytes, 0);
        compared.swap_remove(0);
        assert!(compared.postings.is_empty());
    }

    #[test]
    fn チャンク境界をまたぐ長い列でも同様に挿入と削除ができる() {
        const LONG: usize = RUN * 3 + 1;
        let mut compared = Compared::default();
        for n in 0..LONG as u32 {
            compared.push(n);
            if n as usize % RUN < 2 {
                compared.check();
            }
        }
        assert!(matches!(compared.postings, Postings::Runs(_)));
        let peak = compared.heap_bytes;
        for call in 0..LONG {
            let left = compared.model.len();
            compared.swap_remove(call * 7919 % left);
            if left % RUN < 3 {
                compared.check();
                compared.push(call as u32);
                compared.swap_remove(left / 2);
                compared.check();
            }
            if left == RUN {
                assert!(matches!(compared.postings, Postings::Many(_)));
                assert!(compared.heap_bytes < peak / 2);
            }
        }
        assert!(compared.postings.is_empty());
        assert_eq!(compared.heap_bytes, 0);
    }
}
