pub type MaskKey = [u8; 4];

pub fn apply_mask(data: &mut [u8], key: MaskKey) {
    if key == [0; 4] {
        return;
    }
    let word = u32::from_ne_bytes(key);
    let wide = (u64::from(word) << 32) | u64::from(word);
    let (blocks, tail) = data.as_chunks_mut::<8>();
    for block in blocks {
        *block = (u64::from_ne_bytes(*block) ^ wide).to_ne_bytes();
    }
    for (byte, key) in tail.iter_mut().zip(key.iter().cycle()) {
        *byte ^= key;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_the_definition_at_every_length_and_phase() {
        let key = [0x37, 0xfa, 0x21, 0x3d];
        for len in 0..70 {
            let source: Vec<u8> = (0..len as u8).map(|i| i.wrapping_mul(7)).collect();
            let expected: Vec<u8> = source
                .iter()
                .enumerate()
                .map(|(i, b)| b ^ key[i % 4])
                .collect();
            for split in 0..=len {
                let mut data = source.clone();
                let (head, tail) = data.split_at_mut(split);
                apply_mask(head, key);
                let mut rotated = key;
                rotated.rotate_left(split % 4);
                apply_mask(tail, rotated);
                assert_eq!(data, expected, "len={len} split={split}");
            }
        }
    }
}
