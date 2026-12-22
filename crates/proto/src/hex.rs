const DIGITS: &[u8; 16] = b"0123456789abcdef";

const INVALID: u8 = 0xff;

const VALUES: [u8; 256] = {
    let mut table = [INVALID; 256];
    let mut i = 0;
    while i < 16 {
        table[DIGITS[i] as usize] = i as u8;
        i += 1;
    }
    table
};

pub fn decode<const N: usize>(text: &[u8]) -> Option<[u8; N]> {
    let (pairs, rest) = text.as_chunks::<2>();
    if pairs.len() != N || !rest.is_empty() {
        return None;
    }
    let mut out = [0; N];
    let mut seen = 0;
    for (byte, [high, low]) in out.iter_mut().zip(pairs) {
        let (high, low) = (VALUES[usize::from(*high)], VALUES[usize::from(*low)]);
        seen |= high | low;
        *byte = (high << 4) | (low & 0x0f);
    }
    (seen != INVALID).then_some(out)
}

pub fn write(bytes: &[u8], out: &mut Vec<u8>) {
    let start = out.len();
    out.resize(start + bytes.len() * 2, 0);
    let (_, digits) = out.split_at_mut(start);
    let (pairs, _) = digits.as_chunks_mut::<2>();
    for (pair, byte) in pairs.iter_mut().zip(bytes) {
        *pair = [
            DIGITS[usize::from(byte >> 4)],
            DIGITS[usize::from(byte & 0x0f)],
        ];
    }
}

pub fn encode(bytes: &[u8]) -> String {
    bytes
        .iter()
        .flat_map(|byte| [byte >> 4, byte & 0x0f])
        .map(|digit| char::from(DIGITS[usize::from(digit)]))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 往復で元に戻る() {
        let bytes: [u8; 256] = std::array::from_fn(|i| i as u8);
        let text = encode(&bytes);
        assert_eq!(decode::<256>(text.as_bytes()), Some(bytes));
        let mut out = b"x".to_vec();
        write(&bytes, &mut out);
        assert_eq!(out, format!("x{text}").into_bytes());
    }

    #[test]
    fn 長さが違えば読まない() {
        assert_eq!(decode::<2>(b"0102"), Some([1, 2]));
        assert_eq!(decode::<2>(b"010"), None);
        assert_eq!(decode::<2>(b"01020"), None);
        assert_eq!(decode::<2>(b"010203"), None);
        assert_eq!(decode::<2>(b""), None);
        assert_eq!(decode::<0>(b""), Some([]));
    }

    #[test]
    fn 小文字の数字以外はどの位置でも読まない() {
        for byte in 0..=255u8 {
            let ok = matches!(byte, b'0'..=b'9' | b'a'..=b'f');
            assert_eq!(decode::<1>(&[byte, b'0']).is_some(), ok, "{byte:#x}");
            assert_eq!(decode::<1>(&[b'0', byte]).is_some(), ok, "{byte:#x}");
        }
    }
}
