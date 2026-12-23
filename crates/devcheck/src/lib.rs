#![forbid(unsafe_code)]

mod web;

pub use web::{css_comment_lines, html_comment_lines, javascript_comment_lines};

const TEST_ONLY: [&str; 7] = ["#", "[", "cfg", "(", "test", ")", "]"];
const DECLARATIONS: [&str; 9] = [
    "const", "enum", "fn", "impl", "let", "static", "struct", "trait", "type",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RustTokenKind {
    Comment,
    String,
    Other,
}

#[derive(Debug, Clone, Copy)]
struct RustToken<'a> {
    kind: RustTokenKind,
    text: &'a [u8],
    line: usize,
}

impl RustToken<'_> {
    fn is(&self, text: &str) -> bool {
        self.text == text.as_bytes()
    }
}

struct RustTokens<'a> {
    bytes: &'a [u8],
    at: usize,
    line: usize,
}

impl<'a> RustTokens<'a> {
    fn of(source: &'a str) -> Self {
        Self {
            bytes: source.as_bytes(),
            at: 0,
            line: 1,
        }
    }
}

impl<'a> Iterator for RustTokens<'a> {
    type Item = RustToken<'a>;

    fn next(&mut self) -> Option<RustToken<'a>> {
        let bytes = self.bytes;
        while bytes.get(self.at)?.is_ascii_whitespace() {
            self.line += usize::from(bytes[self.at] == b'\n');
            self.at += 1;
        }
        let (start, line) = (self.at, self.line);
        let (kind, end) = match (bytes[start], bytes.get(start + 1)) {
            (b'/', Some(b'/')) => {
                let rest = bytes[start..].iter();
                let len = rest.take_while(|&&byte| byte != b'\n').count();
                (RustTokenKind::Comment, start + len)
            }
            (b'/', Some(b'*')) => (
                RustTokenKind::Comment,
                skip_block_comment(bytes, start + 2, &mut self.line),
            ),
            (b'"', _) => (
                RustTokenKind::String,
                skip_quoted(bytes, start + 1, &mut self.line),
            ),
            (b'\'', _) => (RustTokenKind::Other, skip_char_or_lifetime(bytes, start)),
            (byte, _) if is_ident_byte(byte) => match raw_string_hashes(bytes, start) {
                Some((inside, hashes)) => (
                    RustTokenKind::String,
                    skip_raw_string(bytes, inside, hashes, &mut self.line),
                ),
                None => (RustTokenKind::Other, skip_ident(bytes, start)),
            },
            _ => (RustTokenKind::Other, start + 1),
        };
        self.at = end.min(bytes.len());
        Some(RustToken {
            kind,
            text: &bytes[start..self.at],
            line,
        })
    }
}

pub fn rust_comment_lines(source: &str) -> Vec<usize> {
    RustTokens::of(source)
        .filter(|token| token.kind == RustTokenKind::Comment)
        .map(|token| token.line)
        .collect()
}

pub fn rust_non_ascii_string_lines_outside_tests(source: &str) -> Vec<usize> {
    let tokens: Vec<RustToken<'_>> = RustTokens::of(source)
        .filter(|token| token.kind != RustTokenKind::Comment)
        .collect();
    let mut found = Vec::new();
    let mut i = 0;
    while let Some(token) = tokens.get(i) {
        if starts_test_only_item(&tokens[i..]) {
            i = end_of_item(&tokens, i + TEST_ONLY.len());
            continue;
        }
        if token.kind == RustTokenKind::String && !token.text.is_ascii() {
            found.push(token.line);
        }
        i += 1;
    }
    found
}

fn starts_test_only_item(tokens: &[RustToken<'_>]) -> bool {
    tokens.len() >= TEST_ONLY.len()
        && tokens
            .iter()
            .zip(TEST_ONLY)
            .all(|(token, text)| token.is(text))
}

fn end_of_item(tokens: &[RustToken<'_>], mut i: usize) -> usize {
    let mut depth = 0;
    let mut is_declaration = false;
    while let Some(token) = tokens.get(i) {
        match token.text {
            b"(" | b"[" | b"{" => depth += 1,
            b")" | b"]" | b"}" if depth == 0 => return i,
            b"}" if depth == 1 => return i + 1,
            b")" | b"]" | b"}" => depth -= 1,
            b";" if depth == 0 => return i + 1,
            b"," if depth == 0 && !is_declaration => return i + 1,
            _ => is_declaration |= DECLARATIONS.iter().any(|word| token.is(word)),
        }
        i += 1;
    }
    i
}

pub fn shell_comment_lines(source: &str) -> Vec<usize> {
    let bytes = source.as_bytes();
    let mut found = Vec::new();
    let mut line = 1;
    let mut in_single = false;
    let mut in_double = false;
    let mut word_start = true;
    let mut i = 0;
    if bytes.starts_with(b"#!") {
        while i < bytes.len() && bytes[i] != b'\n' {
            i += 1;
        }
    }
    while i < bytes.len() {
        let byte = bytes[i];
        if byte == b'\n' {
            line += 1;
            word_start = true;
            i += 1;
            continue;
        }
        if in_single {
            in_single = byte != b'\'';
        } else if byte == b'\\' {
            if bytes.get(i + 1) == Some(&b'\n') {
                line += 1;
            }
            i += 1;
        } else if in_double {
            in_double = byte != b'"';
        } else if byte == b'\'' {
            in_single = true;
        } else if byte == b'"' {
            in_double = true;
        } else if byte == b'#' && word_start {
            found.push(line);
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        word_start =
            !in_single && !in_double && matches!(byte, b' ' | b'\t' | b';' | b'&' | b'|' | b'(');
        i += 1;
    }
    found
}

fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80
}

fn skip_ident(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && is_ident_byte(bytes[i]) {
        i += 1;
    }
    i
}

fn raw_string_hashes(bytes: &[u8], start: usize) -> Option<(usize, usize)> {
    let mut i = start;
    if matches!(bytes.get(i), Some(b'b' | b'c')) {
        i += 1;
    }
    if bytes.get(i) != Some(&b'r') {
        return None;
    }
    i += 1;
    let hashes_start = i;
    while bytes.get(i) == Some(&b'#') {
        i += 1;
    }
    (bytes.get(i) == Some(&b'"')).then_some((i + 1, i - hashes_start))
}

fn skip_raw_string(bytes: &[u8], mut i: usize, hashes: usize, line: &mut usize) -> usize {
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            *line += 1;
        } else if bytes[i] == b'"' {
            let closing = &bytes[i + 1..];
            if closing.len() >= hashes && closing[..hashes].iter().all(|&b| b == b'#') {
                return i + 1 + hashes;
            }
        }
        i += 1;
    }
    i
}

fn skip_quoted(bytes: &[u8], mut i: usize, line: &mut usize) -> usize {
    while i < bytes.len() {
        match bytes[i] {
            b'"' => return i + 1,
            b'\\' => {
                if bytes.get(i + 1) == Some(&b'\n') {
                    *line += 1;
                }
                i += 2;
            }
            b'\n' => {
                *line += 1;
                i += 1;
            }
            _ => i += 1,
        }
    }
    i
}

fn skip_block_comment(bytes: &[u8], mut i: usize, line: &mut usize) -> usize {
    let mut depth = 1;
    while i < bytes.len() && depth > 0 {
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            depth += 1;
            i += 2;
        } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
            depth -= 1;
            i += 2;
        } else {
            if bytes[i] == b'\n' {
                *line += 1;
            }
            i += 1;
        }
    }
    i
}

fn skip_char_or_lifetime(bytes: &[u8], quote: usize) -> usize {
    let first = quote + 1;
    match bytes.get(first) {
        Some(b'\\') => {
            let mut i = first + 2;
            while i < bytes.len() && bytes[i] != b'\'' && bytes[i] != b'\n' {
                i += 1;
            }
            i + 1
        }
        Some(&byte) => {
            let width = match byte {
                0xF0.. => 4,
                0xE0.. => 3,
                0xC0.. => 2,
                _ => 1,
            };
            if bytes.get(first + width) == Some(&b'\'') {
                first + width + 1
            } else {
                first
            }
        }
        None => first,
    }
}
