use std::hash::{BuildHasher, DefaultHasher, Hash, RandomState};

const ODD: u32 = 0x9E37_79B1;

#[derive(Debug, Clone)]
pub(crate) struct SecretSeeded {
    state: RandomState,
    #[cfg(test)]
    pub(crate) kept_bits: u32,
}

impl SecretSeeded {
    pub(crate) fn new() -> Self {
        Self {
            state: RandomState::new(),
            #[cfg(test)]
            kept_bits: !0,
        }
    }

    #[inline]
    pub(crate) fn hasher(&self) -> DefaultHasher {
        self.state.build_hasher()
    }

    pub(crate) fn hash_one(&self, value: &impl Hash) -> u32 {
        self.shorten(self.state.hash_one(value))
    }

    #[inline]
    pub(crate) fn shorten(&self, full: u64) -> u32 {
        self.keep((full >> 32) as u32)
    }

    #[inline]
    pub(crate) fn hash_of_small(&self, value: u32) -> u32 {
        self.keep(value.wrapping_mul(ODD))
    }

    #[inline]
    fn keep(&self, short: u32) -> u32 {
        #[cfg(test)]
        let short = short & self.kept_bits;
        short
    }
}
