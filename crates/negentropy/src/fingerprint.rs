use sha2::{Digest, Sha256};

use crate::{
    ID_LEN, Id,
    cost::count_hash,
    varint::{VARINT_MAX_LEN, varint},
};

pub(crate) const FINGERPRINT_LEN: usize = 16;

pub(crate) type Fingerprint = [u8; FINGERPRINT_LEN];

const LIMB_LEN: usize = 8;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct IdSum([u64; ID_LEN / LIMB_LEN]);

impl IdSum {
    pub fn add(&mut self, id: &Id) {
        let (limbs, _) = id.as_chunks::<LIMB_LEN>();
        let mut carry = false;
        for (limb, bytes) in self.0.iter_mut().zip(limbs) {
            (*limb, carry) = limb.carrying_add(u64::from_le_bytes(*bytes), carry);
        }
    }

    pub fn minus(mut self, other: Self) -> Self {
        let mut borrow = false;
        for (limb, other_limb) in self.0.iter_mut().zip(other.0) {
            (*limb, borrow) = limb.borrowing_sub(other_limb, borrow);
        }
        self
    }

    pub fn fingerprint(self, count: usize) -> Fingerprint {
        count_hash();
        let bytes = (self.0.iter())
            .flat_map(|limb| limb.to_le_bytes())
            .chain(varint(count as u64));
        let mut input = [0; ID_LEN + VARINT_MAX_LEN];
        let mut len = 0;
        for (slot, byte) in input.iter_mut().zip(bytes) {
            *slot = byte;
            len += 1;
        }
        let digest: [u8; 32] = Sha256::digest(input.get(..len).unwrap_or_default()).into();
        digest.first_chunk().copied().unwrap_or_default()
    }
}
