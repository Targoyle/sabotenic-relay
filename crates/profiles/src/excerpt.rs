use std::fmt::Display;

const MAX_CHARS: usize = 200;
const CUT: &str = "...";

pub fn excerpt(text: impl Display) -> String {
    let text = text.to_string();
    let mut chars = text.chars();
    let shown: String = chars
        .by_ref()
        .take(MAX_CHARS)
        .flat_map(char::escape_debug)
        .collect();
    match chars.next() {
        Some(_) => shown + CUT,
        None => shown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 制御文字と表示の向きを変える文字をエスケープする() {
        assert_eq!(excerpt("rate-limited: slow"), "rate-limited: slow");
        assert_eq!(excerpt("a\r\nb\u{1b}[31m"), "a\\r\\nb\\u{1b}[31m");
        assert_eq!(excerpt("a\u{202e}b\u{2028}"), "a\\u{202e}b\\u{2028}");
        assert_eq!(excerpt("日本語"), "日本語");
    }

    #[test]
    fn 長い文字列は途中で切る() {
        assert_eq!(excerpt("あ".repeat(200)), "あ".repeat(200));
        assert_eq!(excerpt("あ".repeat(201)), "あ".repeat(200) + "...");
        assert!(excerpt("\u{1}".repeat(1_000_000)).len() < 2000);
    }
}
