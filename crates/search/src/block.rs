use crate::{bytes::pack_bits, cost::count_block_read};

pub(crate) const BLOCK_LEN: usize = 128;

const MOST_LOW_BITS: u32 = 31;
const MOST_HIGH_BITS_PER_VALUE: u32 = 5;
const MOST_PACKED_BYTES: usize = BLOCK_LEN * MOST_LOW_BITS as usize / 8;

pub(crate) struct Block {
    values: [u32; BLOCK_LEN],
    len: usize,
}

impl Block {
    pub(crate) fn empty() -> Self {
        Self {
            values: [0; BLOCK_LEN],
            len: 0,
        }
    }

    pub(crate) fn values(&self) -> &[u32] {
        &self.values[..self.len]
    }

    pub(crate) fn clear(&mut self) {
        self.len = 0;
    }

    pub(crate) fn is_full(&self) -> bool {
        self.len == BLOCK_LEN
    }

    pub(crate) fn push(&mut self, value: u32) {
        self.values[self.len] = value;
        self.len += 1;
    }

    pub(crate) fn encode_after_first(&self, out: &mut Vec<u8>) {
        if self.len < 2 {
            return;
        }
        let mut gaps = [0; BLOCK_LEN];
        let gaps = &mut gaps[..self.len - 1];
        for (gap, pair) in gaps.iter_mut().zip(self.values().windows(2)) {
            *gap = pair[1] - pair[0] - 1;
        }
        let low_bits = best_low_bits(gaps);
        out.push(low_bits as u8);
        pack_bits(gaps.iter().map(|gap| u64::from(*gap)), low_bits, out);
        let (mut byte, mut filled) = (0u8, 0);
        for gap in gaps {
            filled += *gap >> low_bits;
            while filled >= 8 {
                out.push(byte);
                byte = 0;
                filled -= 8;
            }
            byte |= 1 << filled;
            filled += 1;
        }
        out.push(byte);
    }

    pub(crate) fn decode(
        &mut self,
        first: u32,
        len: usize,
        bytes: &[u8],
        limit: u32,
    ) -> Option<()> {
        count_block_read();
        self.len = 0;
        if len == 0 || len > BLOCK_LEN || first >= limit {
            return None;
        }
        self.values[0] = first;
        if len == 1 {
            self.len = 1;
            return bytes.is_empty().then_some(());
        }
        let (&low_bits, bytes) = bytes.split_first()?;
        let low_bits = u32::from(low_bits);
        if low_bits > MOST_LOW_BITS {
            return None;
        }
        let packed_len = ((len - 1) * low_bits as usize).div_ceil(8);
        let (lows, highs) = bytes.split_at_checked(packed_len)?;
        let values = &mut self.values[..len];
        unpack(lows, low_bits, &mut values[1..]);

        let mut value = u64::from(first);
        let mut previous_one = -1i64;
        let mut rest = values[1..].iter_mut();
        for (n, word) in highs.chunks(8).enumerate() {
            let mut padded = [0; 8];
            padded[..word.len()].copy_from_slice(word);
            let mut ones = u64::from_le_bytes(padded);
            let start = n as i64 * 64;
            while ones != 0 {
                let low = rest.next()?;
                let one = start + i64::from(ones.trailing_zeros());
                let high = u32::try_from(one - previous_one - 1).ok()?;
                value += (u64::from(high) << low_bits | u64::from(*low)) + 1;
                if value >= u64::from(limit) {
                    return None;
                }
                *low = value as u32;
                previous_one = one;
                ones &= ones - 1;
            }
        }
        if rest.next().is_some() || previous_one as usize / 8 + 1 != highs.len() {
            return None;
        }
        self.len = len;
        Some(())
    }
}

fn best_low_bits(gaps: &[u32]) -> u32 {
    let bits_of = |value: u32| u32::BITS - value.leading_zeros();
    let widest = bits_of(gaps.iter().fold(0, |all, gap| all | gap));
    let sum: u64 = gaps.iter().map(|gap| u64::from(*gap)).sum();
    let average = sum / gaps.len().max(1) as u64;
    let near_best = bits_of(average as u32);
    let least = widest.saturating_sub(MOST_HIGH_BITS_PER_VALUE);
    let most = widest.min(MOST_LOW_BITS);
    let encoded_bits = |low_bits: &u32| -> u64 {
        let highs: u64 = gaps.iter().map(|gap| u64::from(gap >> low_bits)).sum();
        highs + gaps.len() as u64 * u64::from(*low_bits)
    };
    (near_best.saturating_sub(1)..=near_best)
        .map(|low_bits| low_bits.clamp(least, most))
        .min_by_key(encoded_bits)
        .unwrap_or(most)
}

fn unpack(bytes: &[u8], width: u32, values: &mut [u32]) {
    let mut padded = [0; MOST_PACKED_BYTES + 8];
    padded[..bytes.len()].copy_from_slice(bytes);
    let mask = (1u64 << width) - 1;
    for (n, value) in values.iter_mut().enumerate() {
        let bit = n * width as usize;
        let word = padded[bit / 8..]
            .first_chunk::<8>()
            .map_or(0, |word| u64::from_le_bytes(*word));
        *value = (word >> (bit % 8) & mask) as u32;
    }
}
