use std::io;

use serde_json::ser::Formatter;

pub const MAX_BYTES: usize = 256;
const REPLACEMENT: &str = "\u{fffd}";

pub fn shortened(bytes: &[u8]) -> String {
    let mut text = String::new();
    for chunk in bytes.utf8_chunks() {
        let replacement = match chunk.invalid() {
            [] => "",
            _ => REPLACEMENT,
        };
        if !push_what_fits(&mut text, chunk.valid()) || !push_what_fits(&mut text, replacement) {
            break;
        }
    }
    text
}

fn push_what_fits(text: &mut String, more: &str) -> bool {
    let fitting = more.floor_char_boundary(MAX_BYTES.saturating_sub(text.len()));
    text.push_str(more.get(..fitting).unwrap_or_default());
    fitting == more.len()
}

pub struct OneLine;

impl Formatter for OneLine {
    fn write_string_fragment<W: ?Sized + io::Write>(
        &mut self,
        writer: &mut W,
        fragment: &str,
    ) -> io::Result<()> {
        let mut rest = fragment;
        while let Some(at) = rest.find(changes_how_a_line_is_shown) {
            let (plain, from_found) = rest.split_at(at);
            writer.write_all(plain.as_bytes())?;
            let mut following = from_found.chars();
            if let Some(found) = following.next() {
                write!(writer, "\\u{:04x}", u32::from(found))?;
            }
            rest = following.as_str();
        }
        writer.write_all(rest.as_bytes())
    }
}

fn changes_how_a_line_is_shown(c: char) -> bool {
    c.is_control() || is_line_separator(c) || is_bidirectional_control(c)
}

fn is_line_separator(c: char) -> bool {
    matches!(c, '\u{2028}' | '\u{2029}')
}

fn is_bidirectional_control(c: char) -> bool {
    matches!(
        c,
        '\u{61C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

#[cfg(test)]
mod tests {
    use serde::Serialize;

    use super::*;

    fn encoded(text: &str) -> String {
        let mut out = Vec::new();
        text.serialize(&mut serde_json::Serializer::with_formatter(
            &mut out, OneLine,
        ))
        .unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn 長い値は文字境界で_256_バイト以内に切り詰める() {
        let most = "x".repeat(MAX_BYTES);
        assert_eq!(shortened(most.as_bytes()), most);
        assert_eq!(shortened(format!("{most}y").as_bytes()), most);
        assert_eq!(shortened("長".repeat(100).as_bytes()), "長".repeat(85));
        let last_does_not_fit = format!("{}🌵", "x".repeat(MAX_BYTES - 3));
        assert_eq!(
            shortened(last_does_not_fit.as_bytes()),
            "x".repeat(MAX_BYTES - 3)
        );
        assert_eq!(shortened(&[0xff; 1000]), REPLACEMENT.repeat(85));
        assert_eq!(shortened(b""), "");
    }

    #[test]
    fn 不正な_utf_8_バイトは置換文字に置き換える() {
        assert_eq!(
            shortened(b"a\xffb\xe3\x81c\xe3"),
            "a\u{fffd}b\u{fffd}c\u{fffd}"
        );
        assert_eq!(shortened("日本".as_bytes()), "日本");
    }

    #[test]
    fn 引用符_制御文字_行区切り文字_双方向制御文字をエスケープする() {
        for (text, expected) in [
            ("a\"b\\c", r#""a\"b\\c""#),
            ("a\nb\r\tc", r#""a\nb\r\tc""#),
            ("\0\u{1b}[31m", r#""\u0000\u001b[31m""#),
            ("\u{7f}\u{85}\u{9b}x", r#""\u007f\u0085\u009bx""#),
            ("a\u{2028}b\u{2029}", r#""a\u2028b\u2029""#),
            ("\u{202a}a\u{202e}b\u{202c}", r#""\u202aa\u202eb\u202c""#),
            (
                "\u{2066}a\u{2069}b\u{2065}\u{206a}",
                "\"\\u2066a\\u2069b\u{2065}\u{206a}\"",
            ),
            ("\u{61c}a\u{200e}b\u{200f}", r#""\u061ca\u200eb\u200f""#),
            ("اللغة العربية", "\"اللغة العربية\""),
            ("👨\u{200d}👩", "\"👨\u{200d}👩\""),
            ("日本語🌵", "\"日本語🌵\""),
            ("", "\"\""),
        ] {
            assert_eq!(encoded(text), expected);
            assert_eq!(serde_json::from_str::<String>(expected).unwrap(), text);
        }
    }
}
