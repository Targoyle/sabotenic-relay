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

pub(crate) fn write_string(text: &str, controls: Controls, out: &mut Vec<u8>) {
    let bytes = text.as_bytes();
    out.reserve(bytes.len() + 2);
    out.push(b'"');
    let mut rest = bytes;
    while let Some(at) = rest
        .iter()
        .position(|byte| ESCAPES[usize::from(*byte)] != PLAIN)
    {
        let (plain, tail) = rest.split_at(at);
        out.extend_from_slice(plain);
        let Some((&byte, tail)) = tail.split_first() else {
            break;
        };
        match ESCAPES[usize::from(byte)] {
            CONTROL => match controls {
                Controls::Verbatim => out.push(byte),
                Controls::Escaped => {
                    out.extend_from_slice(b"\\u00");
                    crate::hex::write(&[byte], out);
                }
            },
            short => out.extend_from_slice(&[b'\\', short]),
        }
        rest = tail;
    }
    out.extend_from_slice(rest);
    out.push(b'"');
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
        write_string(text, controls, &mut out);
        out
    }

    #[test]
    fn 二文字のエスケープは七つだけ() {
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
    fn 残りの制御文字は形によって変わる() {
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
