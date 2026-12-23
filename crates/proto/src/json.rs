#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Controls {
    Verbatim,
    Escaped,
}

const PLAIN: u8 = 0;
const CONTROL: u8 = 1;

const ESCAPES: [u8; 256] = {
    let mut table = [PLAIN; 256];
    let mut i = 0;
    while i < 0x20 {
        table[i] = CONTROL;
        i += 1;
    }
    table[0x08] = b'b';
    table[0x09] = b't';
    table[0x0a] = b'n';
    table[0x0c] = b'f';
    table[0x0d] = b'r';
    table[b'"' as usize] = b'"';
    table[b'\\' as usize] = b'\\';
    table
};

const fn repeat(byte: u8) -> u64 {
    u64::from_le_bytes([byte; 8])
}

const fn high_bits_of_bytes_below(word: u64, limit: u8) -> u64 {
    word.wrapping_sub(repeat(limit)) & !word & repeat(0x80)
}

const fn high_bits_of_bytes_equal(word: u64, byte: u8) -> u64 {
    high_bits_of_bytes_below(word ^ repeat(byte), 1)
}

fn plain_prefix_len(bytes: &[u8]) -> usize {
    let (words, tail) = bytes.as_chunks::<8>();
    for (i, word) in words.iter().enumerate() {
        let word = u64::from_le_bytes(*word);
        let special = high_bits_of_bytes_below(word, 0x20)
            | high_bits_of_bytes_equal(word, b'"')
            | high_bits_of_bytes_equal(word, b'\\');
        if special != 0 {
            return i * 8 + special.trailing_zeros() as usize / 8;
        }
    }
    let in_tail = tail
        .iter()
        .position(|byte| ESCAPES[usize::from(*byte)] != PLAIN)
        .unwrap_or(tail.len());
    words.len() * 8 + in_tail
}

#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FormDependence {
    SameInBothForms,
    DiffersByForm,
}

impl FormDependence {
    pub(crate) fn or(self, other: Self) -> Self {
        match self {
            Self::SameInBothForms => other,
            Self::DiffersByForm => Self::DiffersByForm,
        }
    }
}

pub(crate) fn write_string(text: &str, controls: Controls, out: &mut Vec<u8>) -> FormDependence {
    let mut dependence = FormDependence::SameInBothForms;
    let mut rest = text.as_bytes();
    out.reserve(rest.len() + 2);
    out.push(b'"');
    loop {
        let (plain, tail) = rest.split_at(plain_prefix_len(rest));
        out.extend_from_slice(plain);
        let Some((&byte, tail)) = tail.split_first() else {
            break;
        };
        match ESCAPES[usize::from(byte)] {
            CONTROL => {
                dependence = FormDependence::DiffersByForm;
                match controls {
                    Controls::Verbatim => out.push(byte),
                    Controls::Escaped => {
                        out.extend_from_slice(b"\\u00");
                        crate::hex::write(&[byte], out);
                    }
                }
            }
            short => out.extend_from_slice(&[b'\\', short]),
        }
        rest = tail;
    }
    out.push(b'"');
    dependence
}

pub(crate) fn write_uint(mut value: u64, out: &mut Vec<u8>) {
    let mut digits = [0; 20];
    let mut start = digits.len();
    for (i, digit) in digits.iter_mut().enumerate().rev() {
        *digit = b'0' + (value % 10) as u8;
        value /= 10;
        start = i;
        if value == 0 {
            break;
        }
    }
    out.extend_from_slice(digits.get(start..).unwrap_or_default());
}

pub(crate) fn write_hex(bytes: &[u8], out: &mut Vec<u8>) {
    out.push(b'"');
    crate::hex::write(bytes, out);
    out.push(b'"');
}

#[cfg(test)]
mod tests {
    use super::*;

    fn string(text: &str, controls: Controls) -> Vec<u8> {
        let mut out = Vec::new();
        let _ = write_string(text, controls, &mut out);
        out
    }

    #[test]
    fn エスケープが必要な文字をどの位置でも検出する() {
        for byte in 0..=0x7fu8 {
            let special = byte < 0x20 || byte == b'"' || byte == b'\\';
            for len in 0..40 {
                for at in 0..len {
                    let mut bytes = vec![0xff; len];
                    bytes[at] = byte;
                    let expected = if special { at } else { len };
                    assert_eq!(plain_prefix_len(&bytes), expected, "{byte:#x} {len} {at}");
                }
            }
        }
        assert_eq!(plain_prefix_len(b"0123456\"\"\x01"), 7);
        assert_eq!(plain_prefix_len(b"!!!!!!!!!\x1f!"), 9);
    }

    #[test]
    fn 表現形式に依存するのは二文字エスケープの無い制御文字のみ() {
        let dependence = |text: &str| write_string(text, Controls::Escaped, &mut Vec::new());
        assert_eq!(
            dependence("a\n\"\\\r\t\u{8}\u{c}\u{7f}あ"),
            FormDependence::SameInBothForms
        );
        for text in ["\0", "abc\u{1f}", "\n\u{b}\n"] {
            assert_eq!(dependence(text), FormDependence::DiffersByForm);
        }
    }

    #[test]
    fn 二文字エスケープは七種類のみ() {
        for controls in [Controls::Verbatim, Controls::Escaped] {
            assert_eq!(
                string("\n\"\\\r\t\u{8}\u{c}", controls),
                br#""\n\"\\\r\t\b\f""#
            );
            let plain = "/\u{7f}\u{2028}あ🌵";
            assert_eq!(string(plain, controls), format!("\"{plain}\"").into_bytes());
        }
    }

    #[test]
    fn 二文字エスケープ以外の制御文字は表現形式に依存する() {
        for code in 0..0x20u8 {
            if matches!(code, 0x08 | 0x09 | 0x0a | 0x0c | 0x0d) {
                continue;
            }
            let text = char::from(code).to_string();
            assert_eq!(string(&text, Controls::Verbatim), [b'"', code, b'"']);
            assert_eq!(
                string(&text, Controls::Escaped),
                format!("\"\\u{code:04x}\"").into_bytes()
            );
        }
    }

    #[test]
    fn 整数の境界() {
        for value in [0, 9, 10, 99, 100, 65535, 1_700_000_000, u64::MAX] {
            let mut out = Vec::new();
            write_uint(value, &mut out);
            assert_eq!(out, value.to_string().into_bytes());
        }
    }
}
