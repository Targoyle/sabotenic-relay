pub fn decode<const N: usize>(text: &[u8]) -> Option<[u8; N]> {
    let (pairs, rest) = text.as_chunks::<2>();
    let pairs: &[[u8; 2]; N] = pairs.try_into().ok()?;
    if !rest.is_empty() {
        return None;
    }
    let all_digits = text.iter().fold(true, |all, byte| all & is_digit(*byte));
    let mut out = [0; N];
    for (byte, pair) in out.iter_mut().zip(pairs) {
        *byte = value_of_digits(*pair);
    }
    all_digits.then_some(out)
}

pub fn decode_either_case(text: &[u8]) -> Option<Vec<u8>> {
    let (pairs, rest) = text.as_chunks::<2>();
    let is_hex = rest.is_empty() && text.iter().all(u8::is_ascii_hexdigit);
    is_hex.then(|| pairs.iter().copied().map(value_of_digits).collect())
}

pub fn write(bytes: &[u8], out: &mut Vec<u8>) {
    let start = out.len();
    out.resize(start + bytes.len() * 2, 0);
    let (_, digits) = out.split_at_mut(start);
    let (pairs, _) = digits.as_chunks_mut::<2>();
    for (pair, byte) in pairs.iter_mut().zip(bytes) {
        *pair = digits_of(*byte);
    }
}

pub fn encode(bytes: &[u8]) -> String {
    bytes
        .iter()
        .flat_map(|byte| digits_of(*byte))
        .map(char::from)
        .collect()
}

fn is_digit(byte: u8) -> bool {
    byte.is_ascii_digit() | (b'a'..=b'f').contains(&byte)
}

fn value_of_digits(pair: [u8; 2]) -> u8 {
    let pair = u16::from_be_bytes(pair);
    let is_letter = (pair >> 6) & 0x0101;
    let [high, low] = ((pair & 0x0f0f) + 9 * is_letter).to_be_bytes();
    high << 4 | low
}

fn digits_of(byte: u8) -> [u8; 2] {
    [byte >> 4, byte & 0x0f].map(|value| value + if value < 10 { b'0' } else { b'a' - 10 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn エンコードとデコードの往復で元に戻る() {
        let bytes: [u8; 256] = std::array::from_fn(|i| i as u8);
        let text = encode(&bytes);
        assert_eq!(decode::<256>(text.as_bytes()), Some(bytes));
        let mut out = b"x".to_vec();
        write(&bytes, &mut out);
        assert_eq!(out, format!("x{text}").into_bytes());
    }

    #[test]
    fn 長さが不正ならデコードしない() {
        assert_eq!(decode::<2>(b"0102"), Some([1, 2]));
        assert_eq!(decode::<2>(b"010"), None);
        assert_eq!(decode::<2>(b"01020"), None);
        assert_eq!(decode::<2>(b"010203"), None);
        assert_eq!(decode::<2>(b""), None);
        assert_eq!(decode::<0>(b""), Some([]));
    }

    #[test]
    fn 長さが決まっていない_16_進文字列は_大文字でも小文字でもデコードする() {
        let bytes: Vec<u8> = (0..=255).collect();
        let text = encode(&bytes);
        for text in [text.to_ascii_uppercase(), text] {
            assert_eq!(decode_either_case(text.as_bytes()), Some(bytes.clone()));
        }
        assert_eq!(decode_either_case(b""), Some(vec![]));
        assert_eq!(decode_either_case(b"0"), None);
        assert_eq!(decode_either_case(b"012"), None);
        for byte in 0..=255u8 {
            let ok = byte.is_ascii_hexdigit();
            assert_eq!(decode_either_case(&[byte, b'0']).is_some(), ok, "{byte:#x}");
            assert_eq!(decode_either_case(&[b'0', byte]).is_some(), ok, "{byte:#x}");
        }
    }

    #[test]
    fn 小文字の16進文字以外はどの位置でもデコードしない() {
        for byte in 0..=255u8 {
            let ok = matches!(byte, b'0'..=b'9' | b'a'..=b'f');
            assert_eq!(decode::<1>(&[byte, b'0']).is_some(), ok, "{byte:#x}");
            assert_eq!(decode::<1>(&[b'0', byte]).is_some(), ok, "{byte:#x}");
            for at in 0..64 {
                let mut text = [b'0'; 64];
                text[at] = byte;
                assert_eq!(decode::<32>(&text).is_some(), ok, "{byte:#x} {at}");
            }
        }
    }
}
