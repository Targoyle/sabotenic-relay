use std::hint::black_box;

use criterion::{BatchSize, Criterion, Throughput, criterion_group, criterion_main};
use sabotenic_proto::signing::SigningKey;
use sabotenic_proto::{
    ClientMessage, Event, EventLimits, Filter, FilterLimits, MessageLimits, RelayMessage,
    TagFilter, hex,
};

fn hex_id(seed: u64) -> String {
    hex::encode(&SigningKey::from_seed(seed).pubkey())
}

fn events() -> Vec<(&'static str, Event)> {
    let key = SigningKey::from_seed(1);
    let tag = |name: &str, seed| vec![name.to_owned(), hex_id(seed)];
    vec![
        (
            "note",
            key.sign_event(
                1_700_000_000,
                1,
                vec![tag("e", 10), tag("e", 11), tag("p", 12)],
                "Good morning! Has anyone tried running a relay on a small server? ".repeat(3),
            ),
        ),
        (
            "note_ja",
            key.sign_event(
                1_700_000_000,
                1,
                vec![tag("e", 10), tag("p", 12)],
                "おはようございます。\n今日は「サボテン」に水をやりました🌵 \"かわいい\"\n"
                    .repeat(5),
            ),
        ),
        (
            "contacts",
            key.sign_event(
                1_700_000_000,
                3,
                (0..500).map(|seed| tag("p", seed)).collect(),
                "",
            ),
        ),
        (
            "article",
            key.sign_event(
                1_700_000_000,
                30023,
                vec![vec!["d".into(), "cactus".into()]],
                "Cacti store water in their stems, and their spines are modified leaves.\n"
                    .repeat(400),
            ),
        ),
    ]
}

fn json(event: &Event) -> Vec<u8> {
    let mut out = Vec::new();
    event.write_json(&mut out);
    out
}

fn bench_hex(c: &mut Criterion) {
    let text = hex_id(1);
    let bytes = SigningKey::from_seed(1).pubkey();
    let mut buffer = Vec::new();
    let mut group = c.benchmark_group("hex");
    group.bench_function("decode_32", |b| {
        b.iter(|| hex::decode::<32>(black_box(text.as_bytes())).unwrap());
    });
    group.bench_function("write_32", |b| {
        b.iter(|| {
            buffer.clear();
            hex::write(black_box(&bytes), &mut buffer);
            black_box(buffer.len())
        });
    });
    group.finish();
}

fn bench_event(c: &mut Criterion) {
    let limits = EventLimits::default();
    for (name, event) in events() {
        let bytes = json(&event);
        let mut group = c.benchmark_group(format!("event/{name}"));
        group.throughput(Throughput::Bytes(bytes.len() as u64));
        group.bench_function("parse", |b| {
            b.iter(|| Event::from_json(black_box(&bytes), &limits).unwrap());
        });
        let mut buffer = Vec::new();
        group.bench_function("write_json", |b| {
            b.iter(|| {
                buffer.clear();
                black_box(&event).write_json(&mut buffer);
                black_box(buffer.len())
            });
        });
        group.bench_function("compute_id", |b| {
            b.iter(|| black_box(&event).compute_id(&mut buffer));
        });
        group.bench_function("verify_id_and_write_json", |b| {
            b.iter(|| {
                buffer.clear();
                black_box(&event).verify_id_and_write_json(&mut buffer)
            });
        });
        group.finish();
    }

    let (_, event) = events().remove(0);
    c.bench_function("verify_signature", |b| {
        b.iter(|| black_box(&event).verify_signature_of_claimed_id().unwrap());
    });
}

fn authors_filter(count: u64) -> String {
    let authors: Vec<String> = (0..count)
        .map(|seed| format!("\"{}\"", hex_id(seed)))
        .collect();
    format!(
        r#"{{"authors":[{}],"kinds":[1,6,7],"since":1690000000,"limit":100}}"#,
        authors.join(",")
    )
}

fn bench_filter(c: &mut Criterion) {
    let limits = FilterLimits::default();
    let parse = |json: &str| Filter::from_json_str(json, &limits).unwrap();
    let by_tag = format!(
        r##"{{"#e":["{}","{}"],"kinds":[1,7]}}"##,
        hex_id(10),
        hex_id(20)
    );

    let mut group = c.benchmark_group("filter/parse");
    for (name, json) in [
        ("tag", by_tag.clone()),
        ("authors_10", authors_filter(10)),
        ("authors_500", authors_filter(500)),
    ] {
        group.throughput(Throughput::Bytes(json.len() as u64));
        group.bench_function(name, |b| {
            b.iter(|| Filter::from_json(black_box(json.as_bytes()), &limits).unwrap());
        });
    }
    group.finish();

    let events = events();
    let note = &events[0].1;
    let contacts = &events[2].1;
    let mut group = c.benchmark_group("filter/matches");
    for (name, json, event, expected) in [
        ("tag_hit", by_tag.clone(), note, true),
        (
            "tag_miss",
            format!(r##"{{"#e":["{}"]}}"##, hex_id(20)),
            note,
            false,
        ),
        (
            "tag_miss_500_tags",
            format!(r##"{{"#p":["{}"]}}"##, hex_id(1000)),
            contacts,
            false,
        ),
        ("authors_10_hit", authors_filter(10), note, true),
        ("authors_1_miss", authors_filter(1), note, false),
        ("authors_500_hit", authors_filter(500), note, true),
    ] {
        let filter = parse(&json);
        assert_eq!(filter.matches(event), expected, "{name}");
        group.bench_function(name, |b| {
            b.iter(|| black_box(&filter).matches(black_box(event)));
        });
    }
    group.finish();
}

fn tag_filter(name: u8, values: impl Iterator<Item = String>) -> TagFilter {
    TagFilter {
        name,
        values: values.map(String::into_bytes).collect(),
    }
}

fn event_with_tags(tags: impl Iterator<Item = (char, String)>) -> Event {
    let tags = tags
        .map(|(name, value)| vec![name.to_string(), value])
        .collect();
    SigningKey::from_seed(1).sign_event(1_700_000_000, 1, tags, "")
}

fn bench_heavy_matches(c: &mut Criterion) {
    let letters = || ('A'..='Z').chain('a'..='z');
    let topics = |prefix: &'static str| (0..2_000).map(move |i| format!("{prefix}{i:04}"));
    let with_tags = |tags| Filter {
        tags,
        ..Filter::default()
    };

    let note = &events()[0].1;
    let many_topics = event_with_tags(topics("x").map(|topic| ('t', topic)));
    let all_letters_but_last = event_with_tags(
        (0..1_949)
            .map(|_| ('A', "filler".to_owned()))
            .chain(letters().take(51).map(|name| (name, "wanted".to_owned()))),
    );
    let mut group = c.benchmark_group("filter/matches_heavy");
    for (name, filter, event) in [
        (
            "values_500_note",
            with_tags(vec![tag_filter(b'p', {
                let mut values: Vec<String> = (100..600).map(hex_id).collect();
                values.sort_unstable();
                values.into_iter()
            })]),
            note,
        ),
        (
            "values_2000_tags_2000_sorted",
            with_tags(vec![tag_filter(b't', topics("y"))]),
            &many_topics,
        ),
        (
            "values_2000_tags_2000_unsorted",
            with_tags(vec![tag_filter(b't', topics("y").rev())]),
            &many_topics,
        ),
        (
            "conditions_52_tags_2000",
            with_tags(
                letters()
                    .map(|name| tag_filter(name as u8, std::iter::once("wanted".to_owned())))
                    .collect(),
            ),
            &all_letters_but_last,
        ),
    ] {
        assert!(!filter.matches(event), "{name}");
        group.bench_function(name, |b| {
            b.iter(|| black_box(&filter).matches(black_box(event)));
        });
    }
    group.finish();
}

fn bench_matches_by_value_count(c: &mut Criterion) {
    let events = events();
    let (note, contacts) = (&events[0].1, &events[2].1);
    let mut group = c.benchmark_group("filter/matches_by_value_count");
    for count in [1, 8, 16, 32, 64] {
        let mut keys: Vec<[u8; 32]> = (1_000..)
            .take(count)
            .map(|seed| SigningKey::from_seed(seed).pubkey())
            .collect();
        keys.sort_unstable();
        let by_tag = Filter {
            tags: vec![tag_filter(b'p', keys.iter().map(|key| hex::encode(key)))],
            ..Filter::default()
        };
        let by_last_author = Event {
            pubkey: keys[count - 1],
            ..note.clone()
        };
        let by_author = Filter {
            authors: Some(keys),
            ..Filter::default()
        };
        for (name, filter, event, expected) in [
            ("tag_miss_1_tag", &by_tag, note, false),
            ("tag_miss_500_tags", &by_tag, contacts, false),
            ("last_author", &by_author, &by_last_author, true),
        ] {
            assert_eq!(filter.matches(event), expected, "{name}/{count}");
            group.bench_function(format!("{name}/{count}"), |b| {
                b.iter(|| black_box(filter).matches(black_box(event)));
            });
        }
    }
    group.finish();
}

fn bench_message(c: &mut Criterion) {
    let limits = MessageLimits::default();
    let events = events();
    let note = json(&events[0].1);
    let note_text = std::str::from_utf8(&note).unwrap();

    let mut group = c.benchmark_group("message/parse");
    for (name, message) in [
        ("event_note", format!(r#"["EVENT",{note_text}]"#)),
        (
            "event_broken",
            format!(r#"["EVENT",{}]"#, note_text.replace("\"sig\"", "\"gis\"")),
        ),
        (
            "req_authors_10",
            format!(r#"["REQ","home",{}]"#, authors_filter(10)),
        ),
        (
            "req_authors_500",
            format!(r#"["REQ","home",{}]"#, authors_filter(500)),
        ),
        (
            "req_authors_500_escaped",
            format!(
                r##"["REQ","home",{},{{"#t":["\u0061"]}}]"##,
                authors_filter(500)
            ),
        ),
        ("close", r#"["CLOSE","home"]"#.to_owned()),
    ] {
        group.throughput(Throughput::Bytes(message.len() as u64));
        group.bench_function(name, |b| {
            b.iter(|| ClientMessage::parse(black_box(message.as_bytes()), &limits));
        });
    }
    group.finish();

    let id = events[0].1.id;
    let mut group = c.benchmark_group("message/write");
    for (name, message) in [
        (
            "event_note",
            RelayMessage::Event {
                subscription_id: "home",
                event_json: &note,
            },
        ),
        (
            "ok",
            RelayMessage::Ok {
                event_id: &id,
                accepted: true,
                message: "",
                params: None,
            },
        ),
        (
            "eose",
            RelayMessage::Eose {
                subscription_id: "home",
                hints: &[],
            },
        ),
    ] {
        let mut buffer = Vec::new();
        group.bench_function(name, |b| {
            b.iter(|| {
                buffer.clear();
                black_box(message).write_to(&mut buffer);
                black_box(buffer.len())
            });
        });
    }
    group.finish();

    let message = format!(r#"["EVENT",{note_text}]"#);
    let parse_event = || match ClientMessage::parse(black_box(message.as_bytes()), &limits) {
        Ok(ClientMessage::Event(event)) => event,
        _ => unreachable!(),
    };
    c.bench_function("ingest/note", |b| {
        b.iter_batched_ref(
            || (Vec::new(), Vec::new()),
            |(scratch, out)| {
                let event = parse_event();
                event.verify(scratch).unwrap();
                event.write_json(out);
            },
            BatchSize::SmallInput,
        );
    });
    c.bench_function("ingest/note_shared", |b| {
        b.iter_batched_ref(
            Vec::new,
            |out| parse_event().verify_and_write_json(out).unwrap(),
            BatchSize::SmallInput,
        );
    });
}

criterion_group!(
    benches,
    bench_hex,
    bench_event,
    bench_filter,
    bench_heavy_matches,
    bench_matches_by_value_count,
    bench_message
);
criterion_main!(benches);
