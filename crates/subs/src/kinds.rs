use crate::memory::allocated;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Kinds {
    Any,
    Few { len: u8, items: [u16; FEW] },
    Many(Box<[u16]>),
}

const FEW: usize = 10;

#[inline]
pub(crate) fn bit(kind: u16) -> u32 {
    1 << (u32::from(kind).wrapping_mul(0x9E37_79B1) >> 27)
}

impl Kinds {
    pub(crate) fn new(kinds: Option<&[u16]>) -> Self {
        let Some(kinds) = kinds else { return Self::Any };
        let mut sorted = kinds.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        if sorted.len() > FEW {
            return Self::Many(sorted.into_boxed_slice());
        }
        let mut items = [0; FEW];
        items[..sorted.len()].copy_from_slice(&sorted);
        Self::Few {
            len: sorted.len() as u8,
            items,
        }
    }

    #[inline]
    pub(crate) fn contains(&self, kind: u16) -> bool {
        match self {
            Self::Any => true,
            Self::Few { len, items } => items.iter().take(usize::from(*len)).any(|&k| k == kind),
            Self::Many(kinds) => kinds.binary_search(&kind).is_ok(),
        }
    }

    pub(crate) fn summary(&self) -> u32 {
        match self {
            Self::Any => !0,
            Self::Few { len, items } => summarize(&items[..usize::from(*len)]),
            Self::Many(kinds) => summarize(kinds),
        }
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        match self {
            Self::Any | Self::Few { .. } => 0,
            Self::Many(kinds) => allocated(size_of_val(&**kinds)),
        }
    }
}

fn summarize(kinds: &[u16]) -> u32 {
    kinds.iter().fold(0, |all, &kind| all | bit(kind))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 個数によらず元の列と同じ結果を返す() {
        for n in [0u16, 1, 2, 10, 11, 12, 300] {
            let source: Vec<u16> = (0..n).rev().chain(0..n).map(|i| i * 7).collect();
            let kinds = Kinds::new(Some(&source));
            for kind in 0..2200 {
                assert_eq!(kinds.contains(kind), source.contains(&kind), "{n} {kind}");
                assert!(!source.contains(&kind) || kinds.summary() & bit(kind) != 0);
            }
        }
        assert!(Kinds::new(None).contains(65535));
        assert_eq!(Kinds::new(None).summary(), !0);
    }

    #[test]
    fn 要約ビットは頻出_kind_を分散させる() {
        let common = [0u16, 1, 2, 3, 4, 5, 6, 7];
        let all = common.iter().fold(0, |all, &k| all | bit(k));
        assert_eq!(all.count_ones(), 8);
    }

    #[test]
    fn サイズは_24_バイト() {
        assert_eq!(size_of::<Kinds>(), 24);
    }
}
