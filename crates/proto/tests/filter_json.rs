use sabotenic_proto::{Event, Filter, FilterError, FilterField, FilterLimits, TagFilter};

fn parse(json: &str) -> Result<Filter, FilterError> {
    Filter::from_json(json.as_bytes(), &FilterLimits::default())
}

fn filter(json: &str) -> Filter {
    parse(json).unwrap()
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
        r##"{{"ids":["{a}"],"authors":["{b}","{a}"],"kinds":[7,1],"since":1,"until":2,"limit":3,"#e":["{b}","{a}"],"#P":["あ",""]}}"##
    );
    assert_eq!(
        filter(&json),
        Filter {
            ids: Some(vec![[0xaa; 32]]),
            authors: Some(vec![[0xaa; 32], [0xbb; 32]]),
            kinds: Some(vec![1, 7]),
            tags: vec![tag(b'e', &[&a, &b]), tag(b'P', &["", "あ"])],
            since: Some(1),
            until: Some(2),
            limit: Some(3),
            search: None,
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
fn 知らない条件は黙って読み飛ばさずに断る() {
    for unknown in [
        r##""#emoji":["x"]"##,
        r##""#":1"##,
        r##""#1":["x"]"##,
        r##""#é":["x"]"##,
        r##""&t":["x"]"##,
        r#""kind":[1]"#,
        r#""e":["x"]"#,
        r#""":null"#,
    ] {
        for json in [
            format!("{{{unknown}}}"),
            format!("{{{unknown},\"kinds\":[1]}}"),
            format!("{{\"kinds\":[1],{unknown}}}"),
        ] {
            assert_eq!(parse(&json), Err(FilterError::UnknownField), "{json}");
        }
    }
    for search in ["\"cactus\"", "\"\"", "null", "{}"] {
        assert_eq!(
            parse(&format!("{{\"search\":{search},\"kinds\":[1]}}")),
            Err(FilterError::SearchNotSupported)
        );
    }
    assert_eq!(filter(r#"{"k\u0069nds":[1]}"#), filter(r#"{"kinds":[1]}"#));
}

#[test]
fn 項目の型と範囲() {
    let digits = "9".repeat(400);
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
        "[65536]",
        "[-1]",
        "[1.0]",
        "[1e2]",
        "[1e400]",
        &format!("[{digits}]"),
        "[\"1\"]",
        "[[1]]",
        "1",
        "null",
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
            "1e400",
            &digits,
            "\"1\"",
            "null",
            "[1]",
        ] {
            ng(format!("{{\"{key}\":{value}}}"), field);
        }
        assert!(parse(&format!("{{\"{key}\":18446744073709551615}}")).is_ok());
    }
    for value in ["\"x\"", "[1]", "[null]", "[[\"x\"]]", "null"] {
        for name in *b"et" {
            ng(
                format!("{{\"#{}\":{value}}}", char::from(name)),
                FilterField::Tag(name),
            );
        }
    }
}

#[test]
fn 整数の項目と文法の両方が誤っていれば先にある方を報告する() {
    use FilterError::{InvalidField, InvalidJson};
    for (json, error) in [
        ("{\"since\":1e400", InvalidField(FilterField::Since)),
        ("{\"kinds\":[1,1e400,,", InvalidField(FilterField::Kinds)),
        ("{\"limit\":null]", InvalidField(FilterField::Limit)),
        ("{\"until\":1]", InvalidJson),
        ("{\"kinds\":[[1", InvalidJson),
        ("{\"since\":01}", InvalidJson),
    ] {
        assert_eq!(parse(json), Err(error), "{json}");
    }
}

#[test]
fn e_と_p_の値は_64_文字の小文字の_16_進数だけ() {
    let good = "ab".repeat(32);
    let bad = [
        String::new(),
        "x".into(),
        "abcd".into(),
        "a".repeat(63),
        "a".repeat(65),
        "A".repeat(64),
        "g".repeat(64),
        "あ".repeat(64),
    ];
    for name in ['e', 'p'] {
        let expected = tag(name as u8, &[&good]);
        assert_eq!(
            filter(&format!("{{\"#{name}\":[\"{good}\"]}}")).tags,
            [expected]
        );
        for bad in &bad {
            assert_eq!(
                parse(&format!("{{\"#{name}\":[\"{good}\",\"{bad}\"]}}")),
                Err(FilterError::InvalidField(FilterField::Tag(name as u8)))
            );
        }
    }
    for name in ['E', 'P', 'a', 'q', 't'] {
        for value in &bad {
            assert_eq!(
                filter(&format!("{{\"#{name}\":[\"{value}\"]}}")).tags,
                [tag(name as u8, &[value])]
            );
        }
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
    let limits = FilterLimits {
        max_values: 2,
        ..FilterLimits::default()
    };
    let parse = |json: &str| Filter::from_json(json.as_bytes(), &limits).map(drop);
    assert_eq!(parse(r##"{"kinds":[1,2],"#t":["a","b"]}"##), Ok(()));
    assert_eq!(
        parse(r#"{"kinds":[1,2,3]}"#),
        Err(FilterError::TooManyValues {
            field: FilterField::Kinds,
            max: 2
        })
    );
    let error = parse(r##"{"#t":["a","a","a"]}"##).unwrap_err();
    assert_eq!(error.to_string(), "filter has more than 2 values in `#t`");
}

#[test]
fn 検索の文字列は_長さの上限を決めたときだけ_そのまま読む() {
    let limits = FilterLimits {
        max_search_bytes: Some(9),
        ..FilterLimits::default()
    };
    let parse = |json: &str| Filter::from_json(json.as_bytes(), &limits);
    let search = |json: &str| parse(json).unwrap().search;
    assert_eq!(search("{}"), None);
    assert_eq!(search(r#"{"search":""}"#).as_deref(), Some(""));
    assert_eq!(
        search(r#"{"search":" a\u3042\n:x"}"#).as_deref(),
        Some(" aあ\n:x")
    );
    assert_eq!(search(r#"{"search":"三文字"}"#).as_deref(), Some("三文字"));
    assert_eq!(
        parse(r#"{"kinds":[1],"search":"三文字x"}"#),
        Err(FilterError::SearchTooLong { max: 9 })
    );
    for value in ["null", "1", "[\"x\"]", "{}"] {
        assert_eq!(
            parse(&format!("{{\"search\":{value}}}")),
            Err(FilterError::InvalidField(FilterField::Search)),
            "{value}"
        );
    }
    assert_eq!(
        parse(r#"{"search":"x","search":"x"}"#),
        Err(FilterError::DuplicateField(FilterField::Search))
    );
    for json in [
        r#"{"search":"x"#,
        r#"{"search":}"#,
        r#"{"search":"\ud800"}"#,
    ] {
        assert_eq!(parse(json), Err(FilterError::InvalidJson), "{json}");
    }
}

#[test]
fn 検索の文字列は_一致の判定にも値の数にも影響しない() {
    let event = Event {
        id: [1; 32],
        pubkey: [2; 32],
        created_at: 1,
        kind: 1,
        tags: vec![],
        content: "cactus".to_owned(),
        sig: [0; 64],
    };
    let filter = Filter {
        kinds: Some(vec![1]),
        search: Some("absent".to_owned()),
        ..Filter::default()
    };
    assert!(filter.matches(&event));
    assert_eq!(filter.value_count(), 1);
    assert!(!filter.is_empty_set());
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
        r#"{"kinds":}"#,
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

#[test]
fn 値の総数は重複を除いたあとの数() {
    let (a, b) = ("aa".repeat(32), "bb".repeat(32));
    let json = format!(
        r##"{{"ids":["{a}"],"authors":["{a}","{b}","{a}"],"kinds":[1,2,3,3],"#e":["{a}"],"#t":["x","y"],"since":1,"until":2,"limit":3}}"##
    );
    assert_eq!(filter(&json).value_count(), 1 + 2 + 3 + 1 + 2);
    assert_eq!(filter("{}").value_count(), 0);
    assert_eq!(filter(r#"{"ids":[],"limit":1}"#).value_count(), 0);
}

#[test]
fn 深い入れ子で_スタックを使い切らない() {
    let depth = 1_000_000;
    let deep = format!("{}{}", "[".repeat(depth), "]".repeat(depth));
    assert_eq!(parse(&deep), Err(FilterError::NotAnObject));
    for (key, field) in [
        ("ids", FilterField::Ids),
        ("kinds", FilterField::Kinds),
        ("since", FilterField::Since),
        ("#t", FilterField::Tag(b't')),
    ] {
        assert_eq!(
            parse(&format!("{{\"{key}\":{deep}}}")),
            Err(FilterError::InvalidField(field))
        );
    }
    assert_eq!(
        parse(&format!("{{\"since\":{}", "[".repeat(depth))),
        Err(FilterError::InvalidJson)
    );
    assert_eq!(
        parse(&format!("{{\"x\":{deep}}}")),
        Err(FilterError::UnknownField)
    );
}

#[test]
fn 値の多い_ids_と_authors_と_kinds_は順序によらず照合する() {
    let event = |n: u8| Event {
        id: [n; 32],
        pubkey: [n; 32],
        created_at: 0,
        kind: n.into(),
        tags: vec![],
        content: String::new(),
        sig: [0; 64],
    };
    let ascending: Vec<u8> = (0..100).map(|n| n * 2).collect();
    let descending: Vec<u8> = ascending.iter().rev().copied().collect();
    let interleaved: Vec<u8> = (0..100).map(|i| ascending[i * 37 % 100]).collect();
    for order in [ascending, descending, interleaved] {
        let ids: Vec<[u8; 32]> = order.iter().map(|&n| [n; 32]).collect();
        for filter in [
            Filter {
                ids: Some(ids.clone()),
                ..Filter::default()
            },
            Filter {
                authors: Some(ids),
                ..Filter::default()
            },
            Filter {
                kinds: Some(order.iter().map(|&n| n.into()).collect()),
                ..Filter::default()
            },
        ] {
            for n in 0..=255 {
                let expected = n < 200 && n % 2 == 0;
                assert_eq!(filter.matches(&event(n)), expected, "{n}");
            }
        }
    }
}
