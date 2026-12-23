use super::{MessageLimits, Request, SubscriptionId};
use crate::filter::{Filter, FilterField, FilterLimits, Sortable, TagFilter, sorted_set};
use crate::hex;

pub(super) fn read_plain_request(after_label: &str, limits: &MessageLimits) -> Option<Request> {
    let mut reader = Reader {
        rest: after_label.as_bytes(),
        values_left: limits.max_total_values,
    };
    if !reader.takes(b',') {
        return None;
    }
    let id = std::str::from_utf8(reader.text()?).ok()?;
    let id = SubscriptionId::new(id).ok()?;
    let mut filters = Vec::new();
    while reader.takes(b',') {
        if filters.len() >= limits.max_filters {
            return None;
        }
        filters.push(reader.filter(&limits.filter)?);
    }
    let is_whole = reader.takes(b']') && reader.is_at_end() && !filters.is_empty();
    is_whole.then_some(Request { id, filters })
}

struct Reader<'a> {
    rest: &'a [u8],
    values_left: usize,
}

impl<'a> Reader<'a> {
    fn skip_whitespace(&mut self) {
        while let [b' ' | b'\t' | b'\n' | b'\r', rest @ ..] = self.rest {
            self.rest = rest;
        }
    }

    fn is_at_end(&mut self) -> bool {
        self.skip_whitespace();
        self.rest.is_empty()
    }

    fn takes(&mut self, wanted: u8) -> bool {
        self.skip_whitespace();
        match self.rest {
            [first, rest @ ..] if *first == wanted => {
                self.rest = rest;
                true
            }
            _ => false,
        }
    }

    fn text(&mut self) -> Option<&'a [u8]> {
        if !self.takes(b'"') {
            return None;
        }
        let end = (self.rest.iter()).position(|byte| matches!(byte, b'"' | b'\\' | ..b' '))?;
        let (text, rest) = self.rest.split_at_checked(end)?;
        self.rest = rest.strip_prefix(b"\"")?;
        Some(text)
    }

    fn hex_text(&mut self) -> Option<&'a [u8; 64]> {
        if !self.takes(b'"') {
            return None;
        }
        let (text, rest) = self.rest.split_first_chunk()?;
        self.rest = rest.strip_prefix(b"\"")?;
        Some(text)
    }

    fn hex_32(&mut self) -> Option<[u8; 32]> {
        hex::decode(self.hex_text()?)
    }

    fn uint(&mut self) -> Option<u64> {
        self.skip_whitespace();
        let digits = (self.rest.iter().take_while(|byte| byte.is_ascii_digit())).count();
        let (text, rest) = self.rest.split_at_checked(digits)?;
        self.rest = rest;
        if let [] | [b'0', _, ..] = text {
            return None;
        }
        text.iter().try_fold(0u64, |value, digit| {
            value.checked_mul(10)?.checked_add(u64::from(digit - b'0'))
        })
    }

    fn list<T: Sortable>(
        &mut self,
        limits: &FilterLimits,
        element: impl Fn(&mut Self) -> Option<T>,
    ) -> Option<Vec<T>> {
        if !self.takes(b'[') {
            return None;
        }
        let mut values = Vec::new();
        let mut is_done = self.takes(b']');
        while !is_done {
            if values.len() >= limits.max_values {
                return None;
            }
            self.values_left = self.values_left.checked_sub(1)?;
            values.push(element(self)?);
            is_done = self.takes(b']');
            if !is_done && !self.takes(b',') {
                return None;
            }
        }
        Some(sorted_set(values))
    }

    fn filter(&mut self, limits: &FilterLimits) -> Option<Filter> {
        if !self.takes(b'{') {
            return None;
        }
        let mut filter = Filter::default();
        let mut is_done = self.takes(b'}');
        while !is_done {
            let field = FilterField::of_key(self.text()?)?;
            if !self.takes(b':') {
                return None;
            }
            self.field(field, limits, &mut filter)?;
            is_done = self.takes(b'}');
            if !is_done && !self.takes(b',') {
                return None;
            }
        }
        Some(filter)
    }

    fn field(
        &mut self,
        field: FilterField,
        limits: &FilterLimits,
        filter: &mut Filter,
    ) -> Option<()> {
        match field {
            FilterField::Ids => set_once(&mut filter.ids, self.list(limits, Self::hex_32)?),
            FilterField::Authors => set_once(&mut filter.authors, self.list(limits, Self::hex_32)?),
            FilterField::Kinds => {
                let kinds = self.list(limits, |reader| reader.uint()?.try_into().ok())?;
                set_once(&mut filter.kinds, kinds)
            }
            FilterField::Since => set_once(&mut filter.since, self.uint()?),
            FilterField::Until => set_once(&mut filter.until, self.uint()?),
            FilterField::Limit => set_once(&mut filter.limit, self.uint()?),
            FilterField::Search => None,
            FilterField::Tag(name) => {
                if filter.tags.iter().any(|tag| tag.name == name) {
                    return None;
                }
                let must_be_hex_32 = FilterField::must_be_hex_32(name);
                let values = self.list(limits, |reader| {
                    if must_be_hex_32 {
                        let text = reader.hex_text()?;
                        hex::decode::<32>(text).map(|_| text.to_vec())
                    } else {
                        reader.text().map(<[u8]>::to_vec)
                    }
                })?;
                filter.tags.push(TagFilter { name, values });
                Some(())
            }
        }
    }
}

fn set_once<T>(place: &mut Option<T>, value: T) -> Option<()> {
    place.replace(value).is_none().then_some(())
}

#[cfg(test)]
mod tests {
    use proptest::collection::vec;
    use proptest::prelude::*;

    use super::super::client::{RequestKind, parse_request_with_serde};
    use super::*;

    const HEX: &str = "00ff1234567890abcdef00ff1234567890abcdef00ff1234567890abcdef0a9f";

    const NUMBERS: [(&str, bool); 14] = [
        ("0", true),
        ("1", true),
        ("10002", true),
        ("65535", true),
        ("65536", true),
        ("18446744073709551615", true),
        ("18446744073709551616", false),
        ("01", false),
        ("00", false),
        ("-0", false),
        ("1.0", false),
        ("1e3", false),
        ("null", false),
        ("\"1\"", false),
    ];

    fn limits() -> MessageLimits {
        MessageLimits {
            max_filters: 3,
            max_total_values: 7,
            filter: FilterLimits {
                max_values: 5,
                max_search_bytes: Some(4),
            },
            ..MessageLimits::default()
        }
    }

    fn plain(message: &str) -> Option<Request> {
        read_plain_request(message.strip_prefix("[\"REQ\"")?, &limits())
    }

    fn with_serde(message: &str) -> Option<Request> {
        parse_request_with_serde(message, RequestKind::Req, &limits()).ok()
    }

    fn list(element: impl Strategy<Value = String>) -> impl Strategy<Value = String> {
        vec(element, 0..4).prop_map(|elements| format!("[{}]", elements.join(",")))
    }

    fn number() -> impl Strategy<Value = String> {
        prop_oneof![
            8 => any::<u16>().prop_map(|number| number.to_string()),
            1 => prop::sample::select(NUMBERS.to_vec()).prop_map(|(text, _)| text.to_owned()),
        ]
    }

    fn hex() -> impl Strategy<Value = String> {
        prop_oneof![
            12 => (0..4u8).prop_map(|head| format!("\"{head}{}\"", &HEX[1..])),
            1 => prop::sample::select(vec![
                format!("\"{}\"", HEX.to_uppercase()),
                format!("\"{}\"", &HEX[1..]),
                format!("\"{HEX}0\""),
                format!("\"{}g\"", &HEX[1..]),
            ]),
        ]
    }

    fn text() -> impl Strategy<Value = String> {
        prop_oneof![
            6 => prop::sample::select(vec!["\"\"", "\"a\"", "\"あ\"", "\"\u{7f}\""]),
            1 => prop::sample::select(vec!["\"b\\n\"", "\"\\u0041\"", "\"\u{1}\"", "\"a"]),
        ]
        .prop_map(str::to_owned)
    }

    fn field() -> impl Strategy<Value = String> {
        let with_key = |keys: &[&'static str], value: BoxedStrategy<String>| {
            (prop::sample::select(keys.to_vec()), value)
                .prop_map(|(key, value)| format!("\"{key}\":{value}"))
        };
        let any_value = prop_oneof![number(), text(), list(number()), list(text()), list(hex())];
        prop_oneof![
            6 => with_key(&["ids", "authors", "#e", "#p", "#E"], list(hex()).boxed()),
            3 => with_key(&["kinds"], list(number()).boxed()),
            6 => with_key(&["since", "until", "limit"], number().boxed()),
            3 => with_key(&["#t", "#d"], list(text()).boxed()),
            1 => with_key(&["ids", "kinds", "limit", "search", "#tt", "x", "#e"], any_value.boxed()),
        ]
    }

    fn filters() -> impl Strategy<Value = String> {
        vec(field(), 0..4).prop_map(|fields| format!("{{{}}}", fields.join(",")))
    }

    fn edited(message: String, edits: &[(prop::sample::Index, usize, &str)]) -> String {
        let mut chars: Vec<char> = message.chars().collect();
        for (at, len, with) in edits {
            let start = at.index(chars.len() + 1).max("[\"REQ\"".len());
            let start = start.min(chars.len());
            let end = (start + len).min(chars.len());
            chars.splice(start..end, with.chars());
        }
        chars.into_iter().collect()
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(4096))]

        #[test]
        fn 直接読めた_req_は_serde_で読んだ結果と一致する(
            id in prop::sample::select(vec!["\"s\"", "\"あ\"", "\"\"", "\"\\\"\"", "1"]),
            filters in vec(filters(), 0..4),
            edits in vec(
                (
                    any::<prop::sample::Index>(),
                    0..3usize,
                    prop::sample::select(vec![
                        "", " ", "\n", "\"", "\\", "[", "]", "{", "}", ",", ":", "0", "-", "A",
                    ]),
                ),
                0..2,
            ),
        ) {
            let parts = std::iter::once(id.to_owned()).chain(filters);
            let message = format!("[\"REQ\",{}]", parts.collect::<Vec<_>>().join(","));
            let message = edited(message, &edits);
            if let Some(request) = plain(&message) {
                prop_assert_eq!(Some(request), with_serde(&message), "{}", message);
            }
        }
    }

    #[test]
    fn エスケープと検索の無い_req_は空白があっても直接読む() {
        for message in [
            format!(r##"["REQ","s",{{"authors":["{HEX}"],"kinds":[1,6],"since":1,"limit":0}}]"##),
            format!(r##"["REQ","s",{{"ids":["{HEX}"]}},{{"#e":["{HEX}"],"#t":["あ",""]}},{{}}]"##),
            format!(
                " [ \"REQ\" , \"s\" , {{ \"#p\" : [ \"{HEX}\" , \"{HEX}\" ] , \"until\" : 9 }} ] \n"
            )
            .replacen(" [ \"REQ\"", "[\"REQ\"", 1),
            r#"["REQ","s",{"kinds":[]}]"#.to_owned(),
        ] {
            let request = plain(&message);
            assert!(request.is_some(), "{message}");
            assert_eq!(request, with_serde(&message), "{message}");
        }
    }

    #[test]
    fn 数は_json_の整数として正しい表記だけを直接読む() {
        for (number, is_plain) in NUMBERS {
            let message = format!("[\"REQ\",\"s\",{{\"since\":{number}}}]");
            let request = plain(&message);
            assert_eq!(request.is_some(), is_plain, "{number}");
            if is_plain {
                assert_eq!(request, with_serde(&message), "{number}");
            }
            let message = format!("[\"REQ\",\"s\",{{\"kinds\":[{number}]}}]");
            let fits = is_plain && number.parse::<u16>().is_ok();
            assert_eq!(plain(&message).is_some(), fits, "{number}");
            assert_eq!(with_serde(&message).is_some(), fits, "{number}");
        }
    }

    #[test]
    fn 上限を超える_req_は直接読まない() {
        let kinds = |count: usize| format!("{{\"kinds\":{:?}}}", (0..count).collect::<Vec<_>>());
        let request = |filters: &[String]| format!("[\"REQ\",\"s\",{}]", filters.join(","));
        for (filters, is_within) in [
            (vec![kinds(5)], true),
            (vec![kinds(6)], false),
            (vec![kinds(5), kinds(2)], true),
            (vec![kinds(5), kinds(3)], false),
            (vec![kinds(1); 3], true),
            (vec![kinds(1); 4], false),
            (vec![], false),
        ] {
            let message = request(&filters);
            assert_eq!(plain(&message).is_some(), is_within, "{message}");
            assert_eq!(with_serde(&message).is_some(), is_within, "{message}");
        }
    }
}
