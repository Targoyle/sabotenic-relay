#![forbid(unsafe_code)]

mod web;

pub use web::{css_comment_lines, html_comment_lines, javascript_comment_lines};

pub fn rust_comment_lines(source: &str) -> Vec<usize> {
    let bytes = source.as_bytes();
    let mut found = Vec::new();
    let mut line = 1;
    let mut i = 0;
    while i < bytes.len() {
        let byte = bytes[i];
        if byte == b'\n' {
            line += 1;
            i += 1;
        } else if byte == b'/' && bytes.get(i + 1) == Some(&b'/') {
            found.push(line);
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if byte == b'/' && bytes.get(i + 1) == Some(&b'*') {
            found.push(line);
            i = skip_block_comment(bytes, i + 2, &mut line);
        } else if byte == b'"' {
            i = skip_quoted(bytes, i + 1, &mut line);
        } else if byte == b'\'' {
            i = skip_char_or_lifetime(bytes, i);
        } else if is_ident_byte(byte) {
            i = match raw_string_hashes(bytes, i) {
                Some((start, hashes)) => skip_raw_string(bytes, start, hashes, &mut line),
                None => skip_ident(bytes, i),
            };
        } else {
            i += 1;
        }
    }
    found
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
