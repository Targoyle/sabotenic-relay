use super::public_url::parse_authority;

pub(super) fn is_web_url(text: &str) -> bool {
    let Some((scheme, rest)) = text.split_once("://") else {
        return false;
    };
    let is_web = ["https", "http"]
        .iter()
        .any(|known| known.eq_ignore_ascii_case(scheme));
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    is_web && parse_authority(authority).is_some() && rest.bytes().all(is_allowed_in_uri)
}

pub(super) fn is_uri(text: &str) -> bool {
    let Some((scheme, rest)) = text.split_once(':') else {
        return false;
    };
    match scheme.to_ascii_lowercase().as_str() {
        "https" | "http" => is_web_url(text),
        _ => is_scheme(scheme) && !rest.is_empty() && rest.bytes().all(is_allowed_in_uri),
    }
}

fn is_scheme(name: &str) -> bool {
    let is_allowed = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.');
    name.starts_with(|c: char| c.is_ascii_alphabetic()) && name.bytes().all(is_allowed)
}

fn is_allowed_in_uri(byte: u8) -> bool {
    byte.is_ascii_graphic()
        && !matches!(
            byte,
            b'"' | b'<' | b'>' | b'\\' | b'^' | b'`' | b'{' | b'|' | b'}'
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    const WEB_URLS: [&str; 6] = [
        "https://relay.example",
        "https://relay.example/icon.png?v=2#top",
        "HTTP://192.0.2.1:8080/",
        "https://[2001:db8::1]:8443/terms.txt",
        "https://relay.example?page=terms",
        "https://relay.example/%E8%A6%8F%E7%B4%84",
    ];
    const NEITHER: [&str; 12] = [
        "",
        "sabotenic-relay",
        "relay.example/icon.png",
        "/icon.png",
        "admin@relay.example",
        "https://",
        "https:///icon.png",
        "https:relay.example",
        "https://relay.example:port/",
        "https://relay.example/利用規約",
        "https://relay.example/a b",
        "://relay.example",
    ];

    #[test]
    fn ホストを持つ_http_と_https_だけを_ウェブの_url_とみなす() {
        for text in WEB_URLS {
            assert!(is_web_url(text), "{text}");
        }
        for text in NEITHER {
            assert!(!is_web_url(text), "{text}");
        }
        for text in ["mailto:admin@relay.example", "wss://relay.example"] {
            assert!(!is_web_url(text), "{text}");
        }
    }

    #[test]
    fn スキームと続きがあるものを_uri_とみなす() {
        for text in WEB_URLS.into_iter().chain([
            "mailto:admin@relay.example",
            "nostr:npub1example",
            "tel:+1-201-555-0123",
            "web+contact:a",
        ]) {
            assert!(is_uri(text), "{text}");
        }
        for text in
            NEITHER
                .into_iter()
                .chain(["mailto:", "mailto:admin @relay.example", "1mailto:a", ":a"])
        {
            assert!(!is_uri(text), "{text}");
        }
    }
}
