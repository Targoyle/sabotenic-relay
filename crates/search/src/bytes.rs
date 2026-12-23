pub(crate) fn push_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

pub(crate) fn take_varint(bytes: &mut &[u8]) -> Option<u64> {
    let mut value = 0;
    for shift in (0..64).step_by(7) {
        let (&byte, rest) = bytes.split_first()?;
        *bytes = rest;
        let bits = u64::from(byte & 0x7F);
        if (bits << shift) >> shift != bits {
            return None;
        }
        value |= bits << shift;
        if byte < 0x80 {
            return Some(value);
        }
    }
    None
}

pub(crate) fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    let bytes = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

pub(crate) fn u64_at(bytes: &[u8], at: usize) -> Option<u64> {
    let bytes = bytes.get(at..at.checked_add(8)?)?;
    Some(u64::from_le_bytes(bytes.try_into().ok()?))
}

pub(crate) fn pack_bits(values: impl IntoIterator<Item = u64>, width: u32, out: &mut Vec<u8>) {
    let mask = (1u128 << width) - 1;
    let (mut pending, mut bits) = (0u128, 0);
    for value in values {
        pending |= (u128::from(value) & mask) << bits;
        bits += width;
        if bits >= 64 {
            out.extend((pending as u64).to_le_bytes());
            pending >>= 64;
            bits -= 64;
        }
    }
    let rest = (pending as u64).to_le_bytes();
    out.extend(rest.iter().take(bits.div_ceil(8) as usize));
}

pub(crate) fn bits_at(bytes: &[u8], at_bit: usize, width: u32) -> Option<u64> {
    if width > 64 {
        return None;
    }
    let end_bit = at_bit.checked_add(width as usize)?;
    let bytes = bytes.get(at_bit / 8..end_bit.div_ceil(8))?;
    let mut padded = [0; 16];
    padded.get_mut(..bytes.len())?.copy_from_slice(bytes);
    let mask = (1u128 << width) - 1;
    Some((u128::from_le_bytes(padded) >> (at_bit % 8) & mask) as u64)
}

const CHECKSUM_FACTOR: u64 = 0x9E37_79B9_7F4A_7C15;

#[derive(Debug, Clone, Default)]
pub(crate) struct Checksum {
    state: u64,
    pending: [u8; 8],
    len: u64,
}

impl Checksum {
    pub(crate) fn of(bytes: &[u8]) -> u64 {
        let mut checksum = Self::default();
        checksum.update(bytes);
        checksum.finish()
    }

    pub(crate) fn update(&mut self, mut bytes: &[u8]) {
        let filled = (self.len % 8) as usize;
        self.len += bytes.len() as u64;
        if filled > 0 {
            let (head, rest) = bytes.split_at(bytes.len().min(8 - filled));
            self.pending[filled..filled + head.len()].copy_from_slice(head);
            bytes = rest;
            if filled + head.len() < 8 {
                return;
            }
            self.mix(u64::from_le_bytes(self.pending));
        }
        let (words, rest) = bytes.as_chunks::<8>();
        for word in words {
            self.mix(u64::from_le_bytes(*word));
        }
        self.pending = [0; 8];
        self.pending[..rest.len()].copy_from_slice(rest);
    }

    fn mix(&mut self, word: u64) {
        self.state = (self.state ^ word)
            .wrapping_mul(CHECKSUM_FACTOR)
            .rotate_left(29);
    }

    pub(crate) fn finish(mut self) -> u64 {
        self.mix(u64::from_le_bytes(self.pending));
        self.mix(self.len);
        self.state ^ self.state >> 32
    }
}
