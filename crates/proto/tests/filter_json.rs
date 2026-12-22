use sabotenic_proto::{Filter, FilterError, FilterField, FilterLimits, ParsedFilter, TagFilter};

fn parse(json: &str) -> Result<ParsedFilter, FilterError> {
    Filter::from_json(json.as_bytes(), &FilterLimits::default())
}

fn filter(json: &str) -> Filter {
    let parsed = parse(json).unwrap();
    assert!(!parsed.has_search);
    parsed.filter
}

fn tag(name: u8, values: &[&str]) -> TagFilter {
    TagFilter {
        name,
        values: values.iter().map(|v| v.as_bytes().to_vec()).collect(),
    }
}

#[test]
fn すべての項目を読む() {
    let (a, b) = ("aa".repeat(32), "bb".repeat(32));
    let json = format!(
        r##"{{"ids":["{a}"],"authors":["{b}","{a}"],"kinds":[7,1],"since":1,"until":2,"limit":3,"#e":["x"],"#P":["あ",""]}}"##
    );
    assert_eq!(
        filter(&json),
        Filter {
            ids: Some(vec![[0xaa; 32]]),
            authors: Some(vec![[0xaa; 32], [0xbb; 32]]),
            kinds: Some(vec![1, 7]),
            tags: vec![tag(b'e', &["x"]), tag(b'P', &["", "あ"])],
            since: Some(1),
            until: Some(2),
            limit: Some(3),
        }
    );
    assert_eq!(filter("{}"), Filter::default());
}

#[test]
fn 空の配列は条件なしにならない() {
    for json in [
        r#"{"ids":[]}"#,
        r#"{"authors":[]}"#,
        r#"{"kinds":[]}"#,
        r##"{"#e":[]}"##,
    ] {
        assert!(filter(json).is_empty_set(), "{json}");
    }
}

#[test]
fn 重複を除く() {
    let a = "aa".repeat(32);
    let json = format!(r##"{{"ids":["{a}","{a}"],"kinds":[1,2,1],"#t":["x","y","x"]}}"##);
    let filter = filter(&json);
    assert_eq!(filter.ids, Some(vec![[0xaa; 32]]));
    assert_eq!(filter.kinds, Some(vec![1, 2]));
    assert_eq!(filter.tags, vec![tag(b't', &["x", "y"])]);
}

#[test]
fn 未知のキーは読み飛ばし_search_は伝える() {
    let base = filter(r#"{"kinds":[1]}"#);
    for extra in [
        r##""#emoji":["x"]"##,
        r##""#":1"##,
        r##""#1":["x"]"##,
        r##""#é":["x"]"##,
        r#""e":["x"],"e":null"#,
        r#""x":{"search":[1.5]}"#,
    ] {
        let json = format!(r#"{{{extra},"kinds":[1]}}"#);
        assert_eq!(filter(&json), base, "{json}");
    }
    for search in ["\"cactus\"", "\"\"", "null", "{}"] {
        let parsed = parse(&format!(r#"{{"search":{search},"kinds":[1]}}"#)).unwrap();
        assert!(parsed.has_search);
        assert_eq!(parsed.filter, base);
    }
}

#[test]
fn 項目の型と範囲() {
    let ng = |json: String, field| {
        assert_eq!(
            parse(&json),
            Err(FilterError::InvalidField(field)),
            "{json}"
        );
    };
    for (key, field) in [("ids", FilterField::Ids), ("authors", FilterField::Authors)] {
        for value in [
            format!("[\"{}\"]", "A".repeat(64)),
            format!("[\"{}\"]", "a".repeat(63)),
            format!("[\"{}\"]", "a".repeat(65)),
            "[\"abcd\"]".into(),
            "[\"\"]".into(),
            "[1]".into(),
            "[null]".into(),
            format!("\"{}\"", "a".repeat(64)),
            "null".into(),
            "{}".into(),
        ] {
            ng(format!("{{\"{key}\":{value}}}"), field);
        }
    }
    for value in [
        "[65536]", "[-1]", "[1.0]", "[1e2]", "[\"1\"]", "[[1]]", "1", "null",
    ] {
        ng(format!("{{\"kinds\":{value}}}"), FilterField::Kinds);
    }
    for (key, field) in [
        ("since", FilterField::Since),
        ("until", FilterField::Until),
        ("limit", FilterField::Limit),
    ] {
        for value in [
            "-1",
            "1.5",
            "1e3",
            "18446744073709551616",
            "\"1\"",
            "null",
            "[1]",
        ] {
            ng(format!("{{\"{key}\":{value}}}"), field);
        }
        assert!(parse(&format!("{{\"{key}\":18446744073709551615}}")).is_ok());
    }
    for value in ["\"x\"", "[1]", "[null]", "[[\"x\"]]", "null"] {
        ng(format!("{{\"#e\":{value}}}"), FilterField::Tag(b'e'));
    }
}

#[test]
fn 同じ項目が二回あれば断る() {
    for (key, value, field) in [
        ("ids", "[]", FilterField::Ids),
        ("authors", "[]", FilterField::Authors),
        ("kinds", "[]", FilterField::Kinds),
        ("since", "1", FilterField::Since),
        ("until", "1", FilterField::Until),
        ("limit", "1", FilterField::Limit),
        ("#e", "[]", FilterField::Tag(b'e')),
    ] {
        assert_eq!(
            parse(&format!("{{\"{key}\":{value},\"{key}\":{value}}}")),
            Err(FilterError::DuplicateField(field))
        );
    }
    assert!(parse(r##"{"#e":[],"#E":[]}"##).is_ok());
}

#[test]
fn 要素の数の上限() {
    let limits = FilterLimits { max_values: 2 };
    let parse = |json: &str| Filter::from_json(json.as_bytes(), &limits).map(drop);
    assert_eq!(parse(r##"{"kinds":[1,2],"#e":["a","b"]}"##), Ok(()));
    assert_eq!(
        parse(r#"{"kinds":[1,2,3]}"#),
        Err(FilterError::TooManyValues {
            field: FilterField::Kinds,
            max: 2
        })
    );
    let error = parse(r##"{"#e":["a","a","a"]}"##).unwrap_err();
    assert_eq!(error.to_string(), "filter has more than 2 values in `#e`");
}

#[test]
fn 文法の誤り() {
    for json in [
        "",
        "{",
        "{}{}",
        "{},",
        r#"{"kinds":[1,]}"#,
        r#"{"kinds":[01]}"#,
        r#"{"x":}"#,
    ] {
        assert_eq!(parse(json), Err(FilterError::InvalidJson), "{json}");
    }
    for json in ["[]", "null", "\"x\"", "1"] {
        assert_eq!(parse(json), Err(FilterError::NotAnObject), "{json}");
    }
    assert_eq!(
        Filter::from_json(b"{\"x\":\"\xff\"}", &FilterLimits::default()),
        Err(FilterError::InvalidUtf8)
    );
}
