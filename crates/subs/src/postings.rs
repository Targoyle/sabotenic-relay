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
    Many(Box<Many>),
}

#[derive(Debug)]
pub(crate) struct Many {
    kinds: Vec<u32>,
    owners: Vec<Owner>,
}

const CHUNK: usize = 16;
const MIN_CAPACITY: usize = 4;

impl Postings {
    pub(crate) fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }

    pub(crate) fn push(&mut self, posting: Posting) -> u32 {
        match self {
            Self::Empty => {
                *self = Self::One(posting);
                0
            }
            Self::One(first) => {
                let mut many = Many {
                    kinds: Vec::with_capacity(MIN_CAPACITY),
                    owners: Vec::with_capacity(MIN_CAPACITY),
                };
                many.push(*first);
                many.push(posting);
                *self = Self::Many(Box::new(many));
                1
            }
            Self::Many(many) => {
                many.push(posting);
                (many.owners.len() - 1) as u32
            }
        }
    }

    pub(crate) fn swap_remove(&mut self, pos: u32) -> Option<Owner> {
        let Self::Many(many) = self else {
            debug_assert!(pos == 0 && !self.is_empty());
            *self = Self::Empty;
            return None;
        };
        many.kinds.swap_remove(pos as usize);
        many.owners.swap_remove(pos as usize);
        let moved = many.owners.get(pos as usize).copied();
        if let ([kinds], [owner]) = (&many.kinds[..], &many.owners[..]) {
            *self = Self::One(Posting {
                kinds: *kinds,
                owner: *owner,
            });
        } else if many.owners.len() < many.owners.capacity() / 4 {
            many.kinds.shrink_to(many.owners.len() * 2);
            many.owners.shrink_to(many.owners.len() * 2);
        }
        moved
    }

    #[inline]
    pub(crate) fn for_each(&self, bit: u32, mut visit: impl FnMut(u32)) {
        match self {
            Self::Empty => {}
            Self::One(posting) => {
                if posting.kinds & bit != 0 {
                    visit(posting.owner.filter);
                }
            }
            Self::Many(many) => {
                for (kinds, owners) in many.kinds.chunks(CHUNK).zip(many.owners.chunks(CHUNK)) {
                    if kinds.iter().fold(0, |all, k| all | k) & bit == 0 {
                        continue;
                    }
                    for (kinds, owner) in kinds.iter().zip(owners) {
                        if kinds & bit != 0 {
                            visit(owner.filter);
                        }
                    }
                }
            }
        }
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        match self {
            Self::Empty | Self::One(_) => 0,
            Self::Many(many) => {
                size_of::<Many>()
                    + many.kinds.capacity() * size_of::<u32>()
                    + many.owners.capacity() * size_of::<Owner>()
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Empty => 0,
            Self::One(_) => 1,
            Self::Many(many) => many.owners.len(),
        }
    }

    #[cfg(test)]
    pub(crate) fn get(&self, pos: u32) -> Option<Posting> {
        match self {
            Self::Empty => None,
            Self::One(posting) => (pos == 0).then_some(*posting),
            Self::Many(many) => Some(Posting {
                kinds: *many.kinds.get(pos as usize)?,
                owner: *many.owners.get(pos as usize)?,
            }),
        }
    }
}

impl Many {
    fn push(&mut self, posting: Posting) {
        if self.owners.len() == self.owners.capacity() {
            let extra = (self.owners.len() / 2).max(MIN_CAPACITY);
            self.kinds.reserve_exact(extra);
            self.owners.reserve_exact(extra);
        }
        self.kinds.push(posting.kinds);
        self.owners.push(posting.owner);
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

    fn found(postings: &Postings, bit: u32) -> Vec<u32> {
        let mut out = Vec::new();
        postings.for_each(bit, |f| out.push(f));
        out.sort_unstable();
        out
    }

    #[test]
    fn 要約の合うものだけを渡す() {
        let mut postings = Postings::default();
        for n in 0..100 {
            assert_eq!(postings.push(posting(n)), n);
        }
        assert_eq!(found(&postings, 1 << 3), vec![3, 35, 67, 99]);
        assert_eq!(found(&postings, 0), Vec::<u32>::new());
        assert_eq!(found(&postings, !0).len(), 100);
    }

    #[test]
    fn 取り除くと末尾が移り_メモリも減る() {
        let mut postings = Postings::default();
        for n in 0..1000 {
            postings.push(posting(n));
        }
        let peak = postings.heap_bytes();
        assert_eq!(
            postings.swap_remove(0),
            Some(Owner {
                filter: 999,
                slot: 0
            })
        );
        assert_eq!(postings.swap_remove(998), None);
        while postings.len() > 10 {
            postings.swap_remove(0);
        }
        assert!(postings.heap_bytes() < peak / 20);
        while postings.len() > 1 {
            postings.swap_remove(0);
        }
        assert!(matches!(postings, Postings::One(_)));
        assert_eq!(postings.heap_bytes(), 0);
        assert_eq!(postings.swap_remove(0), None);
        assert!(postings.is_empty());
    }
}
