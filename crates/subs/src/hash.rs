use std::hash::{BuildHasher, DefaultHasher, Hash, RandomState};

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
        let short = (full >> 32) as u32;
        #[cfg(test)]
        let short = short & self.kept_bits;
        short
    }
}
