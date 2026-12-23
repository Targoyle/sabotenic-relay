use sabotenic_proto::signing::SigningKey;
use sabotenic_proto::{Event, EventError, EventField, EventLimits, VerifyError, hex};

const KNOWN: &str = r#"{"content":"uRuvYr585B80L6rSJiHocw==?iv=oh6LVqdsYYol3JfFnXTbPA==","created_at":1640839235,"id":"2be17aa3031bdcb006f0fce80c146dea9c1c0268b0af2398bb673365c6444d45","kind":4,"pubkey":"f86c44a2de95d9149b51c6a29afeabba264c18e2fa7c49de93424a0c56947785","sig":"a5d9290ef9659083c490b303eb7ee41356d8778ff19f2f91776c8dc4443388a64ffcf336e61af4c25c05ac3ae952d1ced889ed655b67790891222aaa15b99fdd","tags":[["p","13adc511de7e1cfcf1c6b7f6365fb5a03442d7bcacf565ea57fa7770912c023d"]]}"#;

fn parse(json: &str) -> Result<Event, EventError> {
    Event::from_json(json.as_bytes(), &EventLimits::default())
}

fn write(event: &Event) -> String {
    let mut out = Vec::new();
    event.write_json(&mut out);
    String::from_utf8(out).unwrap()
}

fn preimage(event: &Event) -> Vec<u8> {
    let mut out = Vec::new();
    event.write_id_preimage(&mut out);
    out
}

fn with(field: EventField, value: Option<&str>) -> String {
    let id = format!("\"{}\"", "1".repeat(64));
    let pubkey = format!("\"{}\"", "2".repeat(64));
    let sig = format!("\"{}\"", "3".repeat(128));
    let members: Vec<String> = [
        (EventField::Id, id.as_str()),
        (EventField::Pubkey, &pubkey),
        (EventField::CreatedAt, "1700000000"),
        (EventField::Kind, "1"),
        (EventField::Tags, r#"[["e","x"]]"#),
        (EventField::Content, r#""hello""#),
        (EventField::Sig, &sig),
    ]
    .into_iter()
    .filter_map(|(f, default)| {
        let value = if f == field { value? } else { default };
        Some(format!("\"{f}\":{value}"))
    })
    .collect();
    format!("{{{}}}", members.join(","))
}

fn valid() -> String {
    with(EventField::Kind, Some("1"))
}

const FIELDS: [EventField; 7] = [
    EventField::Id,
    EventField::Pubkey,
    EventField::CreatedAt,
    EventField::Kind,
    EventField::Tags,
    EventField::Content,
    EventField::Sig,
];

#[test]
fn 既知の公開イベントを検証できる() {
    let event = parse(KNOWN).unwrap();
    assert_eq!(event.kind, 4);
    assert_eq!(event.created_at, 1_640_839_235);
    assert_eq!(event.tags.len(), 1);
    assert_eq!(event.verify(&mut Vec::new()), Ok(()));
    let written = write(&event);
    assert!(written.starts_with(
        r#"{"id":"2be17aa3031bdcb006f0fce80c146dea9c1c0268b0af2398bb673365c6444d45","pubkey":"f86c"#
    ));
    assert_eq!(parse(&written).unwrap(), event);
}

#[test]
fn 二種類のシリアライズ形式() {
    let event = Event {
        id: [0x01; 32],
        pubkey: [0xab; 32],
        created_at: 1_700_000_000,
        kind: 30023,
        tags: vec![
            vec!["d".into(), "a\"b".into()],
            vec![String::new()],
            vec!["x".into(), "\u{1}".into(), String::new()],
        ],
        content: "\n\"\\\r\t\u{8}\u{c} \u{0}\u{1f}\u{7f}/🌵".into(),
        sig: [0xcd; 64],
    };
    let (id, pubkey, sig) = ("01".repeat(32), "ab".repeat(32), "cd".repeat(64));

    assert_eq!(
        String::from_utf8(preimage(&event)).unwrap(),
        format!(
            "[0,\"{pubkey}\",1700000000,30023,[[\"d\",\"a\\\"b\"],[\"\"],[\"x\",\"\u{1}\",\"\"]],\
             \"\\n\\\"\\\\\\r\\t\\b\\f \u{0}\u{1f}\u{7f}/🌵\"]"
        )
    );
    let json = write(&event);
    assert_eq!(
        json,
        format!(
            "{{\"id\":\"{id}\",\"pubkey\":\"{pubkey}\",\"created_at\":1700000000,\"kind\":30023,\
             \"tags\":[[\"d\",\"a\\\"b\"],[\"\"],[\"x\",\"\\u0001\",\"\"]],\
             \"content\":\"\\n\\\"\\\\\\r\\t\\b\\f \\u0000\\u001f\u{7f}/🌵\",\"sig\":\"{sig}\"}}"
        )
    );
    assert_eq!(parse(&json).unwrap(), event);
}

#[test]
fn 追記は既存の内容を保持する() {
    let event = parse(KNOWN).unwrap();
    let mut out = b"abc".to_vec();
    event.write_json(&mut out);
    event.write_id_preimage(&mut out);
    let expected = [
        b"abc".to_vec(),
        write(&event).into_bytes(),
        preimage(&event),
    ]
    .concat();
    assert_eq!(out, expected);
}

#[test]
fn 空のタグと空の本文() {
    for (tags, expected) in [
        ("[]", vec![]),
        (
            r#"[[""],["a"]]"#,
            vec![vec![String::new()], vec!["a".to_owned()]],
        ),
    ] {
        assert_eq!(
            parse(&with(EventField::Tags, Some(tags))).unwrap().tags,
            expected
        );
    }
    let event = parse(&with(EventField::Content, Some("\"\""))).unwrap();
    assert_eq!(event.content, "");
}

#[test]
fn 文字列のエスケープをデコードする() {
    for (json, expected) in [
        (r#""\n\"\\\/\r\t\b\f""#, "\n\"\\/\r\t\u{8}\u{c}"),
        (r#""\u0000\u001f\u3042""#, "\u{0}\u{1f}あ"),
        (r#""\ud83c\udf35""#, "🌵"),
        (r#""\uD83C\uDF35🌵""#, "🌵🌵"),
    ] {
        let event = parse(&with(EventField::Content, Some(json))).unwrap();
        assert_eq!(event.content, expected, "{json}");
    }
}

#[test]
fn 不正な文字列は_json_エラーになる() {
    for json in [
        r#""\ud83c""#,
        r#""\udf35""#,
        r#""\ud83c\ud83c""#,
        r#""\ud83cx""#,
        r#""\x41""#,
        r#""\u12""#,
        "\"\n\"",
        "\"\u{1}\"",
        "\"abc",
    ] {
        assert_eq!(
            parse(&with(EventField::Content, Some(json))),
            Err(EventError::InvalidJson),
            "{json}"
        );
    }
}

#[test]
fn 不正な_utf8_を拒否する() {
    let json = with(EventField::Content, Some("\"?\""));
    for bad in [
        &b"\xff"[..],
        b"\xc3",
        b"\xed\xa0\x80",
        b"\xf4\x90\x80\x80",
        b"\xc0\x80",
    ] {
        let at = json.find('?').unwrap();
        let bytes = [&json.as_bytes()[..at], bad, &json.as_bytes()[at + 1..]].concat();
        assert_eq!(
            Event::from_json(&bytes, &EventLimits::default()),
            Err(EventError::InvalidUtf8)
        );
    }
    let bytes = [b"{\"x\":\"\xff\",".as_slice(), &json.as_bytes()[1..]].concat();
    assert_eq!(
        Event::from_json(&bytes, &EventLimits::default()),
        Err(EventError::InvalidUtf8)
    );
}

#[test]
fn 未知のキーはスキップする() {
    let json = valid();
    let base = parse(&json).unwrap();
    for extra in [
        r#""x":null"#,
        r#""ID":1,"ID":2"#,
        r#""relays":["wss://a.invalid",{"b":[1.5e3,-0,true]}]"#,
        r#""":"""#,
    ] {
        let first = format!("{{{extra},{}", &json[1..]);
        let last = format!("{},{extra}}}", &json[..json.len() - 1]);
        assert_eq!(parse(&first).as_ref(), Ok(&base), "{extra}");
        assert_eq!(parse(&last).as_ref(), Ok(&base), "{extra}");
    }
    let escaped = json.replacen("\"kind\"", "\"k\\u0069nd\"", 1);
    assert_eq!(parse(&escaped), Ok(base));
}

#[test]
fn 必須のキーの欠落と重複() {
    let json = valid();
    for field in FIELDS {
        assert_eq!(
            parse(&with(field, None)),
            Err(EventError::MissingField(field))
        );
        let twice = format!("{},\"{field}\":null}}", &json[..json.len() - 1]);
        assert_eq!(parse(&twice), Err(EventError::DuplicateField(field)));
    }
}

#[test]
fn 項目の型と範囲() {
    let ok = |field, value: &str| {
        let result = parse(&with(field, Some(value)));
        assert!(result.is_ok(), "{field}: {value}: {result:?}");
    };
    let ng = |field, value: &str| {
        assert_eq!(
            parse(&with(field, Some(value))),
            Err(EventError::InvalidField(field)),
            "{field}: {value}"
        );
    };

    for (field, len) in [
        (EventField::Id, 64),
        (EventField::Pubkey, 64),
        (EventField::Sig, 128),
    ] {
        let quoted = |text: String| format!("\"{text}\"");
        ok(field, &quoted("0".repeat(len)));
        ok(field, &quoted("f".repeat(len)));
        ng(field, &quoted("0".repeat(len - 1)));
        ng(field, &quoted("0".repeat(len - 2)));
        ng(field, &quoted("0".repeat(len + 1)));
        ng(field, &quoted("0".repeat(len + 2)));
        ng(field, &quoted("F".repeat(len)));
        ng(field, &quoted("g".repeat(len)));
        ng(field, &quoted(format!("{}é", "0".repeat(len - 2))));
        ng(field, "\"\"");
        ng(field, "null");
        ng(field, "0");
        ng(field, "[]");
    }

    for value in ["0", "1700000000", "18446744073709551615"] {
        ok(EventField::CreatedAt, value);
    }
    for value in ["0", "65535"] {
        ok(EventField::Kind, value);
    }
    ng(EventField::Kind, "65536");
    for field in [EventField::CreatedAt, EventField::Kind] {
        for value in [
            "-1",
            "-0",
            "1.0",
            "1.5",
            "1e3",
            "1E0",
            "18446744073709551616",
            "99999999999999999999999999999999",
            "1e400",
            "-1e400",
            "1e-400",
            &"9".repeat(400),
            "\"1\"",
            "null",
            "true",
            "[1]",
            "{}",
        ] {
            ng(field, value);
        }
    }

    for value in [
        "null",
        "{}",
        "\"\"",
        "[\"e\"]",
        "[null]",
        "[[1]]",
        "[[\"e\",null]]",
        "[[\"e\",[]]]",
        "[[[\"e\"]]]",
        "[{}]",
    ] {
        ng(EventField::Tags, value);
    }
    for value in ["null", "1", "[]", "{}", "false"] {
        ng(EventField::Content, value);
    }
}

#[test]
fn 整数項目と構文の両方にエラーがあれば先頭側を報告する() {
    use EventError::{InvalidField, InvalidJson};
    for (json, error) in [
        ("{\"kind\":1e400", InvalidField(EventField::Kind)),
        ("{\"kind\":\"1\",,", InvalidField(EventField::Kind)),
        (
            "{\"created_at\":18446744073709551616]",
            InvalidField(EventField::CreatedAt),
        ),
        ("{\"kind\":1]", InvalidJson),
        ("{\"kind\":[1", InvalidJson),
        ("{\"kind\":01}", InvalidJson),
        ("{\"created_at\":-}", InvalidJson),
    ] {
        assert_eq!(
            Event::from_json(json.as_bytes(), &EventLimits::default()),
            Err(error),
            "{json}"
        );
    }
}

#[test]
fn 構文エラー() {
    let json = valid();
    for bad in [
        String::new(),
        "{".into(),
        "}".into(),
        "nul".into(),
        "{\"id\"}".into(),
        "{id:1}".into(),
        format!("{json}{json}"),
        format!("{json},"),
        format!("{json}\u{c}"),
        format!("\u{feff}{json}"),
        json.replace("}", ",}"),
        json[..json.len() - 1].to_owned(),
        with(EventField::Kind, Some("01")),
        with(EventField::Kind, Some("+1")),
        with(EventField::Kind, Some("1.")),
        with(EventField::Kind, Some("NaN")),
        with(EventField::Tags, Some("[[\"e\",]]")),
    ] {
        assert_eq!(parse(&bad), Err(EventError::InvalidJson), "{bad}");
    }
    for bad in ["[]", "null", "1", "\"{}\"", "true"] {
        assert_eq!(parse(bad), Err(EventError::NotAnObject), "{bad}");
    }
    assert!(parse(&format!(" \t\r\n{json}\n ")).is_ok());
}

#[test]
fn 要素の無いタグは_位置によらず拒否する() {
    for tags in [
        "[[]]",
        "[[ ]]",
        r#"[[],["a"]]"#,
        r#"[["a"],[]]"#,
        r#"[["a"],[],["b"]]"#,
    ] {
        let error = parse(&with(EventField::Tags, Some(tags))).unwrap_err();
        assert_eq!(error, EventError::EmptyTag, "{tags}");
        assert_eq!(error.to_string(), "event has a tag without elements");
    }
}

#[test]
fn サイズ上限() {
    let json = with(EventField::Tags, Some(r#"[["a","b"],["c"],["d"]]"#));
    let limits = EventLimits {
        max_bytes: json.len(),
        max_tags: 3,
        max_tag_elements: 2,
        max_total_tag_elements: 4,
    };
    let parse = |limits: EventLimits| Event::from_json(json.as_bytes(), &limits).map(drop);
    assert_eq!(parse(limits.clone()), Ok(()));
    let max = json.len() - 1;
    assert_eq!(
        parse(EventLimits {
            max_bytes: max,
            ..limits.clone()
        }),
        Err(EventError::TooLarge { max })
    );
    assert_eq!(
        parse(EventLimits {
            max_tags: 2,
            ..limits.clone()
        }),
        Err(EventError::TooManyTags { max: 2 })
    );
    assert_eq!(
        parse(EventLimits {
            max_tag_elements: 1,
            ..limits.clone()
        }),
        Err(EventError::TooManyTagElements { max: 1 })
    );
    let error = parse(EventLimits {
        max_total_tag_elements: 3,
        ..limits
    })
    .unwrap_err();
    assert_eq!(error, EventError::TooManyTotalTagElements { max: 3 });
    assert_eq!(
        error.to_string(),
        "event has more than 3 tag elements in total"
    );

    let max = 3;
    let limits = EventLimits {
        max_bytes: max,
        ..EventLimits::default()
    };
    assert_eq!(
        Event::from_json(b"\xff\xff\xff\xff", &limits),
        Err(EventError::TooLarge { max })
    );
    assert_eq!(
        Event::from_json(b"\xff\xff\xff", &limits),
        Err(EventError::InvalidUtf8)
    );
}

#[test]
fn 短い要素を多数含むイベントを要素総数の既定上限で拒否する() {
    let event_with = |tags: Vec<Vec<&str>>| {
        let tags = serde_json::to_string(&tags).unwrap();
        with(EventField::Tags, Some(&tags))
    };
    let mut tags = vec![vec!["a"; 8]; 2_000];
    let event = parse(&event_with(tags.clone())).unwrap();
    assert_eq!(event.tags.iter().map(Vec::len).sum::<usize>(), 16_000);

    tags[1_999].push("a");
    let too_many = Err(EventError::TooManyTotalTagElements { max: 16_000 });
    assert_eq!(parse(&event_with(tags)), too_many);

    let packed = event_with(vec![vec![""; 250]; 160]);
    assert!(packed.len() < EventLimits::default().max_bytes);
    assert_eq!(parse(&packed), too_many);
}

#[test]
fn 深いネストでスタックオーバーフローしない() {
    let limits = EventLimits {
        max_bytes: 10_000_000,
        ..EventLimits::default()
    };
    let depth = 1_000_000;
    let deep = format!("{}{}", "[".repeat(depth), "]".repeat(depth));
    let parse = |json: &str| Event::from_json(json.as_bytes(), &limits);

    let json = valid();
    assert!(parse(&format!("{{\"x\":{deep},{}", &json[1..])).is_ok());
    assert_eq!(
        parse(&format!("{{\"x\":{}", "[".repeat(depth))),
        Err(EventError::InvalidJson)
    );
    assert_eq!(
        parse(&format!("{{\"x\":{}", "{\"a\":".repeat(depth))),
        Err(EventError::InvalidJson)
    );
    assert_eq!(
        parse(&with(EventField::Tags, Some(&deep))),
        Err(EventError::InvalidField(EventField::Tags))
    );
    assert_eq!(
        parse(&with(EventField::Kind, Some(&deep))),
        Err(EventError::InvalidField(EventField::Kind))
    );
    assert_eq!(parse(&deep), Err(EventError::NotAnObject));
}

#[test]
fn 検証は_id_と署名を個別に判定する() {
    let key = SigningKey::from_seed(1);
    let good = key.sign_event(1, 1, vec![vec!["t".into(), "x".into()]], "hello");
    let mut scratch = b"dirty".to_vec();
    assert_eq!(good.verify_id(&mut scratch), Ok(()));
    assert_eq!(good.verify_signature_of_claimed_id(), Ok(()));
    assert_eq!(good.verify(&mut scratch), Ok(()));

    let mut changed = good.clone();
    changed.content.push('!');
    assert_eq!(
        changed.verify_id(&mut scratch),
        Err(VerifyError::IdMismatch)
    );
    assert_eq!(changed.verify_signature_of_claimed_id(), Ok(()));
    assert_eq!(changed.verify(&mut scratch), Err(VerifyError::IdMismatch));

    changed.id = changed.compute_id(&mut scratch);
    assert_eq!(changed.verify_id(&mut scratch), Ok(()));
    assert_eq!(
        changed.verify(&mut scratch),
        Err(VerifyError::InvalidSignature)
    );

    let mut other = good.clone();
    other.pubkey = SigningKey::from_seed(2).pubkey();
    other.id = other.compute_id(&mut scratch);
    assert_eq!(
        other.verify(&mut scratch),
        Err(VerifyError::InvalidSignature)
    );

    other.pubkey = [0xff; 32];
    assert_eq!(
        other.verify_signature_of_claimed_id(),
        Err(VerifyError::InvalidPubkey)
    );
}

#[test]
fn 検証に成功したときのみ_json_を追記する() {
    let good = SigningKey::from_seed(1).sign_event(1, 1, vec![], "a\u{1}b");
    for verify in [
        Event::verify_and_write_json,
        Event::verify_id_and_write_json,
    ] {
        let mut out = b"x".to_vec();
        assert_eq!(verify(&good, &mut out), Ok(()));
        assert_eq!(out, format!("x{}", write(&good)).into_bytes());
    }

    let mut wrong_id = good.clone();
    wrong_id.created_at += 1;
    let mut wrong_sig = good.clone();
    wrong_sig.sig[63] ^= 1;
    for (event, id_only, both) in [
        (
            wrong_id,
            Err(VerifyError::IdMismatch),
            Err(VerifyError::IdMismatch),
        ),
        (wrong_sig, Ok(()), Err(VerifyError::InvalidSignature)),
    ] {
        let mut out = b"x".to_vec();
        assert_eq!(event.verify_and_write_json(&mut out), both);
        assert_eq!(out, b"x");
        assert_eq!(event.verify_id_and_write_json(&mut out), id_only);
        assert_eq!(out.len() > 1, id_only.is_ok());
    }
}

struct IdVector {
    tags: &'static [&'static [&'static str]],
    content: &'static str,
    accepted: &'static [&'static str],
    rejected: &'static [&'static str],
}

const ID_VECTOR_PUBKEY: &str = "f9308a019258c31049344f85f89d5229b531c845836f99b08601f113bce036f9";

const PYTHON_ID_VECTORS: [IdVector; 4] = [
    IdVector {
        tags: &[&["t", "a\"b"]],
        content: "line1\nline2\t\"q\" \\ / \u{7f} \u{2028} あ🌵",
        accepted: &["72e2e0e62d5e48ef423cb44c1d885e335c07b7b2b6c38927fa0fc11ff39c5c2d"],
        rejected: &[
            "322550748b30bb5c1c47eb929146b1b7c46da1330d780791817e4f4b266a5470",
            "3bdd38ef70e4ddb74f7d7d42a1e01f2733a20b9de9c274cc73c810c1ac7f041f",
        ],
    },
    IdVector {
        tags: &[&["t", "x"]],
        content: "nul\0 esc\u{1b} us\u{1f}",
        accepted: &[
            "5f1efc71d7125eb53adaeb75ee721a5cfed3a80bc9ccbd5015ed1b72588413cd",
            "14384d546918d67d40ae375167255265ad72452a2de52389a212796228da55ef",
        ],
        rejected: &["ad20ddda58f0a247ecb6a779c6463320bfe69b686708450c09a7b3322caa05d4"],
    },
    IdVector {
        tags: &[&["t", "v\u{b}t"], &["e", "\u{1}"]],
        content: "hello",
        accepted: &[
            "8cf37ce4485b5f40ce191935549c003d195242771ae622ecf9f88447bf362f15",
            "f08a046622cc0188aaeb37d013a47132df331ced1fb45d6dd22e368f78ee8885",
        ],
        rejected: &["e4f728a2bcfffc9b95a82e243a8869e290ece36a363441d5c4adfae7519266d7"],
    },
    IdVector {
        tags: &[&["alt", "\u{1b}[0m"]],
        content: "\u{8}\u{c}\r\u{2}\u{7f}\u{1e}",
        accepted: &[
            "719e4fff9d5f25e1a80313c2016fcdb5c17b399944fd41a527b8f9686b12a5e9",
            "71edf807f0a97901c42dbf448f071d2adec23603470008b06acfd6168ea657a3",
        ],
        rejected: &[
            "b9d2107881fee94f56c016b977cbe47431e379f8a3aac5d277a79d32283f789f",
            "e7f378f56dcb1434d0cf0ad991b11c9597b95932b311bfdfc421ebd63fc5a873",
            "0850079d3b670c1d807f192072b6db939822b8724009efa6a946a5c23b13ccad",
            "e24503e13faa8d856e469ee4fd9dcbf90687f0751ad1001a9fe22092dc470dd2",
        ],
    },
];

fn id_checks(event: &Event) -> [Result<(), VerifyError>; 4] {
    [
        event.verify_id(&mut Vec::new()),
        event.verify_id_and_write_json(&mut Vec::new()),
        event.verify(&mut Vec::new()),
        event.verify_and_write_json(&mut Vec::new()),
    ]
}

#[test]
fn id_は入力そのままの形式と標準_json_形式の両方で通る() {
    let mut secret = [0; 32];
    secret[31] = 3;
    let key = SigningKey::from_bytes(secret).unwrap();
    assert_eq!(hex::encode(&key.pubkey()), ID_VECTOR_PUBKEY);

    for vector in PYTHON_ID_VECTORS {
        let tags = vector.tags.iter().map(|tag| {
            let elements = tag.iter().map(|element| element.to_string());
            elements.collect()
        });
        let mut event = key.sign_event(1_700_000_000, 1, tags.collect(), vector.content);
        assert_eq!(hex::encode(&event.id), vector.accepted[0]);
        for (ids, expected) in [
            (vector.accepted, Ok(())),
            (vector.rejected, Err(VerifyError::IdMismatch)),
        ] {
            for id in ids {
                event.id = hex::decode(id.as_bytes()).unwrap();
                event.sig = key.sign_id(&event.id);
                assert_eq!(id_checks(&event), [expected; 4], "{id}");
                assert_eq!(id_checks(&parse(&write(&event)).unwrap()), [expected; 4]);
            }
        }
    }
}

#[test]
fn 非正規な表記の_json_でも検証に通る() {
    let key = SigningKey::from_seed(1);
    let event = key.sign_event(
        1_700_000_000,
        1,
        vec![vec!["t".into(), "A/🌵".into()]],
        "A/B\u{2028}🌵\n\u{7f}é",
    );
    let received = format!(
        "{{ \"sig\" : \"{}\", \"content\":\"\\u0041\\/B\\u2028\\ud83c\\uDF35\\u000a\\u007F\\u00e9\",\n\
         \"tags\":[ [\"\\u0074\" , \"\\u0041\\/\\uD83C\\udf35\"] ],\"k\\u0069nd\":1,\"extra\":[1],\
         \"created_at\":1700000000,\"pubkey\":\"{}\",\"id\":\"{}\"}}",
        hex::encode(&event.sig),
        hex::encode(&event.pubkey),
        hex::encode(&event.id),
    );
    let parsed = parse(&received).unwrap();
    assert_eq!(parsed, event);
    assert_eq!(id_checks(&parsed), [Ok(()); 4]);
    assert_eq!(write(&parsed), write(&event));
}

#[test]
fn エラーメッセージは入力文字列を含まない() {
    let secret = "SECRET-TEXT";
    let json = with(EventField::Kind, Some(&format!("\"{secret}\"")));
    let error = parse(&json).unwrap_err();
    assert_eq!(error.to_string(), "event has an invalid `kind`");
}

#[test]
fn 署名用鍵は番号ごとに一意に決まる() {
    let a = SigningKey::from_seed(7);
    assert_eq!(a.pubkey(), SigningKey::from_seed(7).pubkey());
    assert_ne!(a.pubkey(), SigningKey::from_seed(8).pubkey());
    assert!(SigningKey::from_bytes([0; 32]).is_err());
    assert!(SigningKey::from_bytes([0xff; 32]).is_err());
    assert_eq!(
        format!("{a:?}"),
        format!("SigningKey({})", hex::encode(&a.pubkey()))
    );
}
