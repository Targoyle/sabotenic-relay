const SCHEME: &[u8] = b"data:";
const BASE64_MARK: &[u8] = b";base64,";
const MAX_MEDIA_TYPE_BYTES: usize = 128;
const MIN_PAYLOAD_BYTES: usize = 64;

pub fn contains_base64_data_url(text: &str) -> bool {
    text.match_indices(';').any(|(position, _)| {
        text.as_bytes()
            .split_at_checked(position)
            .is_some_and(|(before, after)| {
                starts_with_marked_payload(after) && ends_with_media_type(before)
            })
    })
}

fn starts_with_marked_payload(text: &[u8]) -> bool {
    text.split_at_checked(BASE64_MARK.len())
        .filter(|(mark, _)| mark.eq_ignore_ascii_case(BASE64_MARK))
        .and_then(|(_, payload)| payload.get(..MIN_PAYLOAD_BYTES))
        .is_some_and(|payload| payload.iter().all(is_base64_letter))
}

fn ends_with_media_type(text: &[u8]) -> bool {
    text.rchunks(SCHEME.len() + MAX_MEDIA_TYPE_BYTES)
        .next()
        .and_then(|nearby| nearby.rsplit(u8::is_ascii_whitespace).next())
        .is_some_and(|word| {
            word.windows(SCHEME.len())
                .any(|part| part.eq_ignore_ascii_case(SCHEME))
        })
}

fn is_base64_letter(byte: &u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'=' | b'-' | b'_')
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn png(payload_bytes: usize) -> String {
        format!("data:image/png;base64,{}", "A".repeat(payload_bytes))
    }

    #[test]
    fn 本体が_64_文字から_data_url_とみなす() {
        assert!(!contains_base64_data_url(&png(0)));
        assert!(!contains_base64_data_url(&png(63)));
        assert!(contains_base64_data_url(&png(64)));
        assert!(contains_base64_data_url(&png(100_000)));
        assert!(!contains_base64_data_url(&format!("{} A", png(63))));
        assert!(!contains_base64_data_url(&format!("{}あ", png(63))));
    }

    #[test]
    fn 本体には_base64_の_2_種類の文字セットとパディングを使える() {
        let payload = "AZaz09+/-_".repeat(6);
        assert!(contains_base64_data_url(&format!(
            "data:;base64,{payload}zz=="
        )));
        for other in ["%2B", ".", "\n", "\\", "\""] {
            let text = format!("data:;base64,{payload}{other}zz==");
            assert!(!contains_base64_data_url(&text), "{other:?}");
        }
    }

    #[test]
    fn 大文字と小文字を区別しない() {
        let payload = "A".repeat(64);
        for head in [
            "DATA:IMAGE/PNG;BASE64,",
            "Data:image/png;Base64,",
            "data:;bASE64,",
        ] {
            assert!(
                contains_base64_data_url(&format!("{head}{payload}")),
                "{head}"
            );
        }
    }

    #[test]
    fn スキームと区切りの間は空白を含まない_128_バイトまで() {
        let found = |between: &str| {
            contains_base64_data_url(&format!("data:{between};base64,{}", "A".repeat(64)))
        };
        assert!(found(""));
        assert!(found("text/plain;charset=utf-8"));
        assert!(found(&"x".repeat(128)));
        assert!(!found(&"x".repeat(129)));
        assert!(found(&"あ".repeat(42)));
        assert!(!found(&"あ".repeat(43)));
        for space in [" ", "\t", "\n", "\r"] {
            assert!(!found(&format!("image/{space}png")), "{space:?}");
        }
        assert!(found(" data:image/png"));
        assert!(found(&format!("{}data:image/png", "x".repeat(200))));
    }

    #[test]
    fn 片方の区切りだけや単なる長い英数字は_data_url_とみなさない() {
        let long = "lnbc1".repeat(1000);
        for text in [
            "",
            "data:",
            ";base64,",
            ";",
            "data:image/png;base64,",
            &long,
            &format!("data:{long}"),
            &format!("data:image/png,{long}"),
            &format!("data:image/png;{long}"),
            &format!(";base64,{long}"),
            &format!("image/png;base64,{long}"),
            &format!(";base64,data:{long}"),
            "画像は data:image/png;base64,... の形で書ける",
        ] {
            assert!(!contains_base64_data_url(text), "{text:?}");
        }
    }

    #[test]
    fn 前に紛らわしい並びがあっても_あとの_data_url_を見つける() {
        for before in [
            "data:",
            "dat",
            ";base64,",
            "data:image/png;base64,",
            "data:image/png;base64,AAAA ",
            "data:image/png;base64",
            ";;;;",
        ] {
            assert!(
                contains_base64_data_url(&format!("{before}{}", png(64))),
                "{before:?}"
            );
        }
    }

    fn fragments() -> impl Strategy<Value = String> {
        let fragment = prop_oneof![
            Just("data:".to_owned()),
            Just(";base64,".to_owned()),
            Just("A".repeat(64)),
            "[;:, A-Za-z0-9+/=]{0,8}",
            any::<String>(),
        ];
        prop::collection::vec(fragment, 0..8).prop_map(|parts| parts.concat())
    }

    proptest! {
        #[test]
        fn data_url_の前後に何を足しても見つける(
            before in fragments(),
            media_type in "[!-~]{0,128}",
            payload in "[A-Za-z0-9+/=_-]{64,80}",
            after in fragments(),
        ) {
            contains_base64_data_url(&before);
            let text = format!("{before}data:{media_type};base64,{payload}{after}");
            prop_assert!(contains_base64_data_url(&text));
        }
    }
}
