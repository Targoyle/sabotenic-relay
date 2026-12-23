const KEYWORDS_BEFORE_REGEX: &[&[u8]] = &[
    b"await",
    b"case",
    b"delete",
    b"do",
    b"else",
    b"in",
    b"instanceof",
    b"new",
    b"of",
    b"return",
    b"throw",
    b"typeof",
    b"void",
    b"yield",
];

pub fn html_comment_lines(source: &str) -> Vec<usize> {
    lines_at(source, &html_comments(source.as_bytes()))
}

pub fn css_comment_lines(source: &str) -> Vec<usize> {
    lines_at(source, &css_comments(source.as_bytes()))
}

pub fn javascript_comment_lines(source: &str) -> Vec<usize> {
    lines_at(source, &javascript_comments(source.as_bytes()))
}

fn lines_at(source: &str, offsets: &[usize]) -> Vec<usize> {
    let line_at = |offset: &usize| {
        let before = &source.as_bytes()[..*offset];
        1 + before.iter().filter(|&&byte| byte == b'\n').count()
    };
    offsets.iter().map(line_at).collect()
}

fn html_comments(bytes: &[u8]) -> Vec<usize> {
    let mut found = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let rest = &bytes[i..];
        if rest.starts_with(b"<!--") {
            found.push(i);
            i = end_of(bytes, i + 2, b"-->");
        } else if rest.starts_with(b"<?") || is_declaration_other_than_doctype(rest) {
            found.push(i);
            i = end_of(bytes, i, b">");
        } else if rest[0] == b'<' && starts_tag(&rest[1..]) {
            let name_start = i + 1;
            let name_end = skip_while(bytes, name_start, |b| b.is_ascii_alphanumeric());
            let name = bytes[name_start..name_end].to_ascii_lowercase();
            i = skip_tag(bytes, name_end);
            if !matches!(
                name.as_slice(),
                b"script" | b"style" | b"textarea" | b"title"
            ) {
                continue;
            }
            let end = start_of_closing_tag(bytes, i, &name);
            let inside = match name.as_slice() {
                b"script" => javascript_comments(&bytes[i..end]),
                b"style" => css_comments(&bytes[i..end]),
                _ => Vec::new(),
            };
            found.extend(inside.into_iter().map(|offset| i + offset));
            i = end;
        } else {
            i += 1;
        }
    }
    found
}

fn is_declaration_other_than_doctype(rest: &[u8]) -> bool {
    rest.strip_prefix(b"<!")
        .is_some_and(|after| !starts_with_ignoring_case(after, b"doctype"))
}

fn starts_tag(after_bracket: &[u8]) -> bool {
    let name = after_bracket.strip_prefix(b"/").unwrap_or(after_bracket);
    name.first().is_some_and(u8::is_ascii_alphabetic)
}

fn skip_tag(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() {
        match bytes[i] {
            b'>' => return i + 1,
            quote @ (b'"' | b'\'') => i = end_of(bytes, i + 1, &[quote]),
            _ => i += 1,
        }
    }
    i
}

fn start_of_closing_tag(bytes: &[u8], from: usize, name: &[u8]) -> usize {
    (from..bytes.len())
        .find(|&i| {
            bytes[i..]
                .strip_prefix(b"</")
                .is_some_and(|after| starts_with_ignoring_case(after, name))
        })
        .unwrap_or(bytes.len())
}

fn css_comments(bytes: &[u8]) -> Vec<usize> {
    let mut found = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let rest = &bytes[i..];
        if rest.starts_with(b"/*") {
            found.push(i);
            i = end_of(bytes, i + 2, b"*/");
        } else if matches!(rest[0], b'"' | b'\'') {
            i = skip_quoted_line(bytes, i);
        } else if is_name_byte(rest[0]) {
            let end = skip_while(bytes, i, is_name_byte);
            let is_url =
                bytes[i..end].eq_ignore_ascii_case(b"url") && bytes.get(end) == Some(&b'(');
            i = if is_url {
                skip_unquoted_url(bytes, end + 1)
            } else {
                end
            };
        } else {
            i += 1;
        }
    }
    found
}

fn skip_unquoted_url(bytes: &[u8], after_parenthesis: usize) -> usize {
    let start = skip_while(bytes, after_parenthesis, |b| b.is_ascii_whitespace());
    match bytes.get(start) {
        Some(b'"' | b'\'') => start,
        _ => end_of(bytes, start, b")"),
    }
}

fn javascript_comments(bytes: &[u8]) -> Vec<usize> {
    let mut found = Vec::new();
    let mut open_braces_are_in_template = Vec::new();
    let mut regex_may_start = true;
    let mut i = 0;
    if bytes.starts_with(b"#!") {
        i = end_of_line(bytes, i);
    }
    while i < bytes.len() {
        let rest = &bytes[i..];
        let byte = rest[0];
        if rest.starts_with(b"//") || rest.starts_with(b"<!--") {
            found.push(i);
            i = end_of_line(bytes, i);
        } else if rest.starts_with(b"/*") {
            found.push(i);
            i = end_of(bytes, i + 2, b"*/");
        } else if byte.is_ascii_whitespace() {
            i += 1;
        } else if is_name_byte(byte) {
            let end = skip_while(bytes, i, is_name_byte);
            regex_may_start = KEYWORDS_BEFORE_REGEX.contains(&&bytes[i..end]);
            i = end;
        } else if matches!(byte, b'"' | b'\'') {
            regex_may_start = false;
            i = skip_quoted_line(bytes, i);
        } else if byte == b'/' && regex_may_start {
            let end = end_of_regex(bytes, i);
            regex_may_start = end.is_none();
            i = end.unwrap_or(i + 1);
        } else {
            let continues_template =
                byte == b'}' && open_braces_are_in_template.pop() == Some(true);
            i += 1;
            if byte == b'`' || continues_template {
                let (end, opens_brace) = skip_template(bytes, i);
                if opens_brace {
                    open_braces_are_in_template.push(true);
                }
                regex_may_start = opens_brace;
                i = end;
            } else {
                if byte == b'{' {
                    open_braces_are_in_template.push(false);
                }
                regex_may_start = !matches!(byte, b')' | b']' | b'}');
            }
        }
    }
    found
}

fn skip_template(bytes: &[u8], mut i: usize) -> (usize, bool) {
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'`' => return (i + 1, false),
            b'$' if bytes.get(i + 1) == Some(&b'{') => return (i + 2, true),
            _ => i += 1,
        }
    }
    (bytes.len(), false)
}

fn end_of_regex(bytes: &[u8], slash: usize) -> Option<usize> {
    let mut in_class = false;
    let mut i = slash + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\n' => return None,
            b'\\' => i += 1,
            b'[' => in_class = true,
            b']' => in_class = false,
            b'/' if !in_class => return Some(i + 1),
            _ => {}
        }
        i += 1;
    }
    None
}

fn skip_quoted_line(bytes: &[u8], quote: usize) -> usize {
    let mut i = quote + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'\n' => return i,
            byte if byte == bytes[quote] => return i + 1,
            _ => i += 1,
        }
    }
    bytes.len()
}

fn is_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$') || byte >= 0x80
}

fn skip_while(bytes: &[u8], from: usize, accepts: impl Fn(u8) -> bool) -> usize {
    let rest = bytes.get(from..).unwrap_or_default();
    from + rest.iter().take_while(|&&byte| accepts(byte)).count()
}

fn end_of_line(bytes: &[u8], from: usize) -> usize {
    skip_while(bytes, from, |byte| byte != b'\n')
}

fn end_of(bytes: &[u8], from: usize, terminator: &[u8]) -> usize {
    let rest = bytes.get(from..).unwrap_or_default();
    rest.windows(terminator.len())
        .position(|window| window == terminator)
        .map_or(bytes.len(), |at| from + at + terminator.len())
}

fn starts_with_ignoring_case(bytes: &[u8], prefix: &[u8]) -> bool {
    bytes
        .get(..prefix.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
}
