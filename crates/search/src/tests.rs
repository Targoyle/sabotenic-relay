use std::collections::BTreeSet;

use proptest::{collection::vec, prelude::*, sample::Index};

use super::*;
use crate::{
    block::{BLOCK_LEN, Block},
    bytes::{Checksum, bits_at, pack_bits, push_varint, take_varint, u64_at},
    cost::blocks_read_during,
};

type Doc = (u64, NormalizedText);

const UNLIMITED: Limits = Limits {
    steps: usize::MAX,
    candidates: usize::MAX,
};

fn docs_of(texts: &[&str]) -> Vec<Doc> {
    (1..)
        .zip(texts)
        .map(|(n, text)| (n * 10, NormalizedText::new(text)))
        .collect()
}

fn memory_of(docs: &[Doc]) -> MemoryIndex {
    let mut index = MemoryIndex::new();
    for (id, text) in docs {
        index.add(*id, text).unwrap();
    }
    index
}

fn segment_of(docs: &[Doc]) -> Vec<u8> {
    memory_of(docs).to_segment()
}

fn merge(segments: &[&[u8]], steps: usize, is_kept: impl Fn(u64) -> bool) -> Vec<u8> {
    let opened: Vec<Segment<'_>> = (segments.iter())
        .map(|bytes| Segment::open(bytes).unwrap())
        .collect();
    let mut merger = Merger::new(&opened).unwrap();
    let (mut merged, mut part) = (Vec::new(), Vec::new());
    while merger.advance(steps, &is_kept, &mut part).unwrap() {
        merged.append(&mut part);
    }
    merged.append(&mut part);
    assert!(!merger.advance(steps, &is_kept, &mut part).unwrap());
    assert!(part.is_empty());
    merged
}

fn candidates(query: &Query, sources: &[Source<'_>], limits: Limits) -> Vec<u64> {
    let mut search = Search::new(query);
    let mut found = Vec::new();
    loop {
        let before = found.len();
        let remains = search.advance(sources, limits, &mut found).unwrap();
        assert!(found.len() - before <= limits.candidates.max(1));
        if !remains {
            break;
        }
    }
    assert!(found.is_sorted_by(|newer, older| newer > older));
    found
}

fn confirmed(query: &Query, docs: &[Doc], candidates: &[u64]) -> Vec<u64> {
    let text_of = |id: &u64| {
        let at = docs.binary_search_by_key(id, |(id, _)| *id);
        &docs[at.expect("候補は追加済み文書のいずれか")].1
    };
    (candidates.iter().copied())
        .filter(|id| query.matches(text_of(id)))
        .collect()
}

fn searched_one_by_one(query: &Query, docs: &[Doc]) -> Vec<u64> {
    (docs.iter().rev())
        .filter(|(_, text)| {
            query
                .terms()
                .iter()
                .all(|term| text.as_str().contains(term))
        })
        .map(|(id, _)| *id)
        .collect()
}

fn found_everywhere(search: &str, docs: &[Doc]) -> Vec<u64> {
    let query = Query::parse(search);
    let memory = memory_of(docs);
    let segment = segment_of(docs);
    let sources = [
        [Source::Memory(&memory)],
        [Source::Segment(Segment::open(&segment).unwrap())],
    ];
    let [in_memory, in_segment] =
        sources.map(|sources| confirmed(&query, docs, &candidates(&query, &sources, UNLIMITED)));
    assert_eq!(in_memory, in_segment);
    assert_eq!(in_memory, searched_one_by_one(&query, docs));
    in_memory
}

#[test]
fn 公開型はスレッド間で共有できる() {
    fn is_shareable<T: Send + Sync>() {}
    is_shareable::<MemoryIndex>();
    is_shareable::<Segment<'_>>();
    is_shareable::<Merger<'_>>();
    is_shareable::<Search>();
    is_shareable::<Query>();
}

fn normalized(raw: &str) -> String {
    NormalizedText::new(raw).as_str().to_owned()
}

#[test]
fn 表記ゆれを正規化で統一する() {
    for (raw, expected) in [
        ("Nostr NOSTR nostr", "nostr nostr nostr"),
        ("ＮＯＳＴＲ　１２３", "nostr 123"),
        ("！？＃＠～", "!?#@~"),
        ("ｶﾀｶﾅ ﾊﾝｶｸ", "カタカナ ハンカク"),
        ("ｶﾞｷﾞｸﾞ ﾊﾟﾋﾟﾌﾟ ｳﾞ ﾜﾞ", "ガギグ パピプ ヴ ヷ"),
        ("か\u{3099}は\u{309A}ハ\u{309A}", "がぱパ"),
        ("カ゛ハ゜", "ガパ"),
        ("あﾞ あ\u{3099} あ゛ ﾟ", "あ゛ あ゛ あ゛ ゜"),
        ("ｺｰﾋｰ｡｢ｦ｣､･", "コーヒー。「ヲ」、・"),
        ("ひらがな カタカナ", "ひらがな カタカナ"),
        ("〜", "~"),
        ("❤\u{FE0F}葛\u{E0100}", "❤葛"),
        ("ÉÀ Привет ΟΔΟΣ οδος", "éà привет οδοσ οδοσ"),
        ("😀👨\u{200D}👩", "😀👨\u{200D}👩"),
    ] {
        assert_eq!(normalized(raw), expected, "{raw}");
    }
}

#[test]
fn どの文字も二回正規化しても一回と同じ結果になる() {
    let mut twice = NormalizedText::default();
    for c in '\0'..=char::MAX {
        let once = normalized(c.encode_utf8(&mut [0; 4]));
        twice.set(&once);
        assert_eq!(twice.as_str(), once, "{c:?}");
    }
}

#[test]
fn 検索語と拡張フィルタを分離する() {
    let query = Query::parse(
        " 東京　Ｎｏｓｔｒ language:ja  東京 include:spam https://example.com/A 12:30 ",
    );
    assert_eq!(
        query.terms(),
        ["https://example.com/a", "東京", "12:30", "nostr"]
    );
    let extensions: Vec<(&str, &str)> = (query.extensions().iter())
        .map(|extension| (extension.key.as_str(), extension.value.as_str()))
        .collect();
    assert_eq!(extensions, [("language", "ja"), ("include", "spam")]);
}

#[test]
fn 拡張フィルタに見えるが検索語として扱う語() {
    for word in [
        ":smile",
        "注意:これ",
        "key:",
        "http://a",
        "1a:b",
        "ai：これ",
        ":",
    ] {
        let query = Query::parse(word);
        assert_eq!(
            (query.terms().len(), query.extensions().len()),
            (1, 0),
            "{word}"
        );
    }
    let query = Query::parse("domain:Example.COM");
    assert_eq!(query.extensions()[0].value, "Example.COM");
}

#[test]
fn サンプル文書を検索できる() {
    let docs = docs_of(&[
        "東京都の天気は晴れ、猫がいる",
        "京都と東の海を歩いた",
        "Nostr のリレーを Rust で書く",
        "ＮＯＳＴＲ の ﾘﾚｰ を試した",
        "Lightning and email, node.js 😀",
        "りれー は ひらがな 😀🎉",
        "",
        "C++ と c# と #nostr",
        "https://example.com/Path?q=1",
    ]);
    for (search, expected) in [
        ("猫", vec![10]),
        ("東京", vec![10]),
        ("東京都", vec![10]),
        ("京都", vec![20, 10]),
        ("都", vec![20, 10]),
        ("東", vec![20, 10]),
        ("nostr", vec![80, 40, 30]),
        ("NOSTR リレー", vec![40, 30]),
        ("ﾘﾚｰ", vec![40, 30]),
        ("リレー", vec![40, 30]),
        ("りれー", vec![60]),
        ("ー", vec![60, 40, 30]),
        ("😀", vec![60, 50]),
        ("😀🎉", vec![60]),
        ("ai", vec![50]),
        ("light", vec![50]),
        ("ghtn", vec![50]),
        ("node.js", vec![50]),
        ("c++", vec![80]),
        ("#", vec![80]),
        ("+ #", vec![80]),
        ("example.com/path", vec![90]),
        ("rust 猫", vec![]),
        ("龘", vec![]),
        ("リレー include:spam", vec![40, 30]),
        ("、", vec![10]),
        ("x", vec![90]),
    ] {
        assert_eq!(found_everywhere(search, &docs), expected, "{search}");
    }
}

#[test]
fn 検索語の無いクエリはすべての文書を返す() {
    let docs = docs_of(&["猫", "", "犬"]);
    assert_eq!(found_everywhere("", &docs), [30, 20, 10]);
    assert_eq!(found_everywhere("language:ja", &docs), [30, 20, 10]);
}

#[test]
fn 索引に存在しない語を含めば候補は空() {
    let docs = docs_of(&["東京の猫", "京都の犬"]);
    let memory = memory_of(&docs);
    for search in ["東京 魚", "zzz", "京東"] {
        let query = Query::parse(search);
        let found = candidates(&query, &[Source::Memory(&memory)], UNLIMITED);
        assert_eq!(found, [0; 0], "{search}");
    }
}

#[test]
fn 単一語として索引にある検索語は一致する文書のみが候補になる() {
    let docs = many_docs(1, 500);
    let memory = memory_of(&docs);
    for search in [
        "あ", "都", "東京", "い", "ガ", "a", "ab", "abc", "1", "!", "😀",
    ] {
        let query = Query::parse(search);
        let found = candidates(&query, &[Source::Memory(&memory)], UNLIMITED);
        assert!(!found.is_empty() && found.len() < docs.len(), "{search}");
        assert_eq!(found, searched_one_by_one(&query, &docs), "{search}");
    }
}

#[test]
fn 非常に長い検索語でも漏れなく一致する() {
    let long: String = (0..3000)
        .map(|n| char::from_u32(0x4E00 + n * 7 % 5000).unwrap())
        .collect();
    let docs = docs_of(&[&long, "短い", &long[3..], &long[..long.len() - 3]]);
    assert_eq!(found_everywhere(&long, &docs), [10]);
    assert_eq!(found_everywhere(&long[3..], &docs), [30, 10]);
}

fn chars_between(first: char, last: char, count: usize) -> String {
    let mut rng = Rng(1);
    let span = last as usize - first as usize + 1;
    (0..count)
        .filter_map(|_| char::from_u32(first as u32 + rng.below(span) as u32))
        .collect()
}

fn registered_grams(text: &str) -> usize {
    let docs = docs_of(&[text]);
    let bytes = segment_of(&docs);
    Segment::open(&bytes).unwrap().gram_count() as usize
}

#[test]
fn 文書_1_件から登録する語の数は_文字の種類が多い長文でも上限に収まる() {
    let most = MAX_GRAMS_PER_DOCUMENT;
    for (first, last) in [('一', '鿿'), ('가', '힣'), ('à', 'ɏ'), ('а', 'я')] {
        let grams = registered_grams(&chars_between(first, last, 40_000));
        assert!((most * 9 / 10..=most).contains(&grams), "{first}: {grams}");
    }
}

#[test]
fn 語の種類が上限より少なければ_長文でも末尾まで登録する() {
    let repeated = "同じ文を繰り返す長文 with a few words. ".repeat(5000);
    let text = format!("{repeated}終端");
    assert!(repeated.len() > 200_000);
    assert_eq!(found_everywhere("終端", &docs_of(&[&text])), [10]);
}

#[test]
fn 語の種類が上限を超える文書は_先頭からの範囲だけが検索に一致する() {
    let kanji = chars_between('一', '鿿', 40_000);
    let docs = docs_of(&[&format!("せんとう {kanji} まつび"), "まつび"]);
    let memory = memory_of(&docs);
    let find = |search: &str| {
        let query = Query::parse(search);
        let sources = [Source::Memory(&memory)];
        confirmed(&query, &docs, &candidates(&query, &sources, UNLIMITED))
    };
    let part = |start: usize| kanji.chars().skip(start).take(8).collect::<String>();
    assert_eq!(find("せんとう"), [10]);
    assert_eq!(find(&part(0)), [10]);
    assert_eq!(find(&part(5000)), [10]);
    assert!(find(&part(30_000)).is_empty());
    assert_eq!(find("まつび"), [20]);
    assert!(find("せんとう まつび").is_empty());
    let last = Query::parse("まつび");
    assert_eq!(searched_one_by_one(&last, &docs), [20, 10]);
}

#[test]
fn id_の境界値を扱える() {
    let docs: Vec<Doc> = [0, 1, u64::MAX - 1, u64::MAX]
        .map(|id| (id, NormalizedText::new("猫")))
        .to_vec();
    assert_eq!(
        found_everywhere("猫", &docs),
        [u64::MAX, u64::MAX - 1, 1, 0]
    );
    let bytes = segment_of(&docs);
    let segment = Segment::open(&bytes).unwrap();
    let query = Query::parse("猫");
    for candidates_per_call in 1..4 {
        let limits = Limits {
            steps: 1,
            candidates: candidates_per_call,
        };
        let found = candidates(&query, &[Source::Segment(segment)], limits);
        assert_eq!(found, [u64::MAX, u64::MAX - 1, 1, 0]);
    }
}

#[test]
fn 昇順でない_id_は追加できない() {
    let mut index = memory_of(&docs_of(&["猫", "犬"]));
    let text = NormalizedText::new("鳥");
    let expected = |id| Err(AddError::NotNewer { id, last: 20 });
    assert_eq!(index.add(20, &text), expected(20));
    assert_eq!(index.add(5, &text), expected(5));
    assert_eq!((index.len(), index.add(21, &text)), (2, Ok(())));
}

#[test]
fn 空の索引を扱える() {
    let memory = MemoryIndex::new();
    let bytes = memory.to_segment();
    let segment = Segment::open(&bytes).unwrap();
    segment.verify().unwrap();
    assert!(segment.is_empty() && memory.is_empty());
    assert_eq!((segment.first_id(), segment.last_id()), (None, None));
    let query = Query::parse("猫");
    let sources = [Source::Memory(&memory), Source::Segment(segment)];
    assert_eq!(candidates(&query, &sources, UNLIMITED), [0; 0]);
    assert_eq!(candidates(&query, &[], UNLIMITED), [0; 0]);
    assert_eq!(merge(&[&bytes, &bytes], 1, |_| true), bytes);
    assert_eq!(merge(&[], 1, |_| true), bytes);
}

#[test]
fn id_範囲が重複するセグメントを拒否する() {
    let docs = docs_of(&["猫", "犬", "鳥"]);
    let (all, last) = (segment_of(&docs), segment_of(&docs[2..]));
    let opened = [&all, &last].map(|bytes| Segment::open(bytes).unwrap());
    assert_eq!(Merger::new(&opened).unwrap_err(), Error::OverlappingSources);
    let result = Search::new(&Query::parse("猫")).advance(
        &opened.map(Source::Segment),
        UNLIMITED,
        &mut Vec::new(),
    );
    assert_eq!(result, Err(Error::OverlappingSources));
}

#[test]
fn マージで全文書を除外すると空のセグメントになる() {
    let docs = docs_of(&["猫", "犬"]);
    let merged = merge(&[&segment_of(&docs)], 1, |_| false);
    assert_eq!(merged, MemoryIndex::new().to_segment());
}

#[test]
fn マージ結果は一括生成したセグメントと同一のバイト列になる() {
    let docs = many_docs(7, 1000);
    let parts: Vec<Vec<u8>> = docs.chunks(170).map(segment_of).collect();
    let parts: Vec<&[u8]> = parts.iter().map(Vec::as_slice).collect();
    let is_kept = |id: u64| !id.is_multiple_of(5);
    let kept: Vec<Doc> = (docs.iter())
        .filter(|(id, _)| is_kept(*id))
        .cloned()
        .collect();
    for steps in [1, 13, usize::MAX] {
        assert!(merge(&parts, steps, |_| true) == segment_of(&docs));
        assert!(merge(&parts, steps, is_kept) == segment_of(&kept));
    }
}

#[test]
fn マージ途中で出力をフラッシュすればメモリ残留量は小さい() {
    let docs = many_docs(11, 20_000);
    let parts: Vec<Vec<u8>> = docs.chunks(5000).map(segment_of).collect();
    let opened: Vec<Segment<'_>> = parts.iter().map(|b| Segment::open(b).unwrap()).collect();
    let mut merger = Merger::new(&opened).unwrap();
    let (mut out, mut most, mut total) = (Vec::new(), 0, 0);
    let mut remains = true;
    while remains {
        remains = merger.advance(16, |_| true, &mut out).unwrap();
        most = most.max(out.len());
        total += out.len();
        out.clear();
    }
    assert!(total > 100_000, "{total}");
    assert!(most < 8192, "{most}");
}

#[test]
fn 形式や仕様が異なるセグメントを開かない() {
    let bytes = segment_of(&docs_of(&["猫"]));
    let changed = |at: usize| {
        let mut bytes = bytes.clone();
        bytes[at] ^= 1;
        Segment::open(&bytes).unwrap_err()
    };
    assert_eq!(changed(0), SegmentError::NotASegment);
    assert_eq!(changed(8), SegmentError::UnsupportedFormat(0));
    assert_eq!(changed(12), SegmentError::DifferentTextRules);
    assert_eq!(changed(13), SegmentError::DifferentTextRules);
    assert_eq!(Segment::open(&[]).unwrap_err(), SegmentError::NotASegment);
}

#[test]
fn 破損したセグメントを番号で特定して除外すれば継続できる() {
    let docs = many_docs(3, 600);
    let parts = [0..200, 200..400, 400..600].map(|range| segment_of(&docs[range]));
    let mut broken = parts[1].clone();
    let footer_at = broken.len() - 64;
    let place = |field: usize| u64_at(&broken, footer_at + field * 8).unwrap() as usize;
    let lists = place(4) + 2 * 16..place(5);
    broken[lists].fill(0xFF);
    let [old, broken, new] =
        [&parts[0], &broken, &parts[2]].map(|bytes| Segment::open(bytes).unwrap());

    let query = Query::parse("あ");
    let mut search = Search::new(&query);
    let mut found = Vec::new();
    let sources = [old, broken, new].map(Source::Segment);
    let error = search.advance(&sources, UNLIMITED, &mut found).unwrap_err();
    let (first_id, reason) = (docs[200].0, SegmentError::Corrupt("gram entry"));
    assert_eq!(error, Error::BrokenSegment { first_id, reason });
    assert!(!found.is_empty());
    assert!(
        !search
            .advance(&[old, new].map(Source::Segment), UNLIMITED, &mut found)
            .unwrap()
    );
    let readable = [&docs[..200], &docs[400..]].concat();
    assert_eq!(
        confirmed(&query, &readable, &found),
        searched_one_by_one(&query, &readable)
    );

    let mut merger = Merger::new(&[old, broken]).unwrap();
    assert_eq!(
        merger.advance(usize::MAX, |_| true, &mut Vec::new()),
        Err(error)
    );
}

#[test]
fn 頻出語でも一回の処理コストは上限で停止する() {
    let docs: Vec<Doc> = (0..30_000u64)
        .map(|n| {
            let text = match n % 300 {
                0 => "あいうabc 猫",
                n if n % 2 == 0 => "あいうabc",
                _ => "いうあbcd",
            };
            (n, NormalizedText::new(text))
        })
        .collect();
    let memory = memory_of(&docs[20_000..]);
    let bytes = segment_of(&docs[..20_000]);
    let sources = [
        Source::Memory(&memory),
        Source::Segment(Segment::open(&bytes).unwrap()),
    ];
    for (search, matches, least_calls) in [
        ("あ", 30_000, 10),
        ("あい うあ", 0, 10),
        ("あいう abc い", 15_000, 10),
        ("猫 あ", 100, 3),
    ] {
        let query = Query::parse(search);
        let most_blocks = 2000 / 48 + query.grams().len() + 1;
        let mut search = Search::new(&query);
        let mut found = Vec::new();
        let mut calls = 0;
        let mut remains = true;
        while remains {
            let limits = Limits {
                steps: 2000,
                candidates: usize::MAX,
            };
            let before = found.len();
            let blocks = blocks_read_during(|| {
                remains = search.advance(&sources, limits, &mut found).unwrap();
            });
            assert!(blocks <= most_blocks, "{blocks}");
            assert!(found.len() - before <= 2000);
            calls += 1;
        }
        assert_eq!(found.len(), matches);
        assert!(calls >= least_calls, "{calls}");
    }
}

#[test]
fn 呼び出し間でセグメント構成が変わっても継続できる() {
    let docs = many_docs(5, 900);
    let query = Query::parse("あ");
    let memory = memory_of(&docs[600..]);
    let parts = [0..200, 200..400, 400..600, 600..900].map(|range| segment_of(&docs[range]));
    let merged = merge(&[&parts[1], &parts[2], &parts[3]], usize::MAX, |_| true);
    let segment = |bytes| Source::Segment(Segment::open(bytes).unwrap());
    let layouts = [
        vec![
            segment(&parts[0]),
            segment(&parts[1]),
            segment(&parts[2]),
            Source::Memory(&memory),
        ],
        parts.iter().map(|bytes| segment(bytes)).collect(),
        vec![segment(&merged), segment(&parts[0])],
    ];
    let limits = Limits {
        steps: 200,
        candidates: 7,
    };
    let mut search = Search::new(&query);
    let mut found = Vec::new();
    for layout in layouts.iter().cycle() {
        if !search.advance(layout, limits, &mut found).unwrap() {
            break;
        }
    }
    assert_eq!(
        confirmed(&query, &docs, &found),
        searched_one_by_one(&query, &docs)
    );
}

#[test]
fn 長いid列でもメモリ索引を途中から走査できる() {
    let docs: Vec<Doc> = (0..60_000u64)
        .map(|n| {
            let is_rare = n % 97 == 3 || n % 10_007 < 3;
            (n, NormalizedText::new(if is_rare { "あ猫" } else { "あ" }))
        })
        .collect();
    let memory = memory_of(&docs);
    let query = Query::parse("猫");
    let expected = searched_one_by_one(&query, &docs);
    for steps in [1, 300] {
        let limits = Limits {
            steps,
            candidates: 5,
        };
        assert_eq!(
            candidates(&query, &[Source::Memory(&memory)], limits),
            expected
        );
    }
    let common = Query::parse("あ");
    let limits = Limits {
        steps: 5000,
        candidates: usize::MAX,
    };
    let found = candidates(&common, &[Source::Memory(&memory)], limits);
    assert_eq!(found.len(), docs.len());
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mixed = (self.0 ^ self.0 >> 30).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        ((mixed ^ mixed >> 31) % n as u64) as usize
    }
}

const FRAGMENTS: &[&str] = &[
    "あ", "い", "う", "あい", "東京", "京都", "都", "猫", "ｶﾞ", "カ", "ガ", "゛", "a", "b", "AB",
    "abc", "1", "Ａ", "é", "、", "!", "😀", "❤️", " ", "\n", "", "",
];

fn text_from(rng: &mut Rng, most: usize) -> String {
    (0..rng.below(most + 1))
        .map(|_| FRAGMENTS[rng.below(FRAGMENTS.len())])
        .collect()
}

fn many_docs(seed: u64, count: usize) -> Vec<Doc> {
    let mut rng = Rng(seed);
    let mut id = 0;
    (0..count)
        .map(|_| {
            id += 1 + rng.below(4) as u64;
            (id, NormalizedText::new(&text_from(&mut rng, 8)))
        })
        .collect()
}

fn text() -> impl Strategy<Value = String> {
    prop_oneof![
        8 => vec(proptest::sample::select(FRAGMENTS), 0..12).prop_map(|parts| parts.concat()),
        1 => ".{0,12}",
    ]
}

fn docs(most: usize) -> impl Strategy<Value = Vec<Doc>> {
    let few = vec((1..5u64, text()), 0..30).prop_map(|items| {
        let mut id = 0;
        (items.iter())
            .map(|(gap, text)| {
                id += gap;
                (id, NormalizedText::new(text))
            })
            .collect()
    });
    let many = (any::<u64>(), 0..most).prop_map(|(seed, count)| many_docs(seed, count));
    prop_oneof![few, many]
}

fn search_from(docs: &[Doc], random: &str, picks: &[Pick]) -> String {
    let mut search = random.to_owned();
    for (doc, start, len) in picks {
        if docs.is_empty() {
            break;
        }
        let chars: Vec<char> = doc.get(docs).1.as_str().chars().collect();
        if !chars.is_empty() {
            search.push(' ');
            search.extend(chars.iter().skip(start.index(chars.len())).take(*len));
        }
    }
    search
}

type Pick = (Index, Index, usize);

fn searches() -> impl Strategy<Value = Vec<(String, Vec<Pick>)>> {
    let random = prop_oneof![4 => Just(String::new()), 1 => text()];
    vec(
        (
            random,
            vec((any::<Index>(), any::<Index>(), 1..6usize), 0..3),
        ),
        1..6,
    )
}

fn split<'a>(docs: &'a [Doc], cuts: &[Index]) -> Vec<&'a [Doc]> {
    let mut places: BTreeSet<usize> = cuts.iter().map(|cut| cut.index(docs.len() + 1)).collect();
    places.extend([0, docs.len()]);
    let places: Vec<usize> = places.into_iter().collect();
    places
        .windows(2)
        .map(|pair| &docs[pair[0]..pair[1]])
        .collect()
}

fn any_limits() -> impl Strategy<Value = Limits> {
    let steps = prop_oneof![0..5usize, 0..2000usize];
    (steps, 0..50usize).prop_map(|(steps, candidates)| Limits { steps, candidates })
}

fn reseal(bytes: &mut [u8]) {
    let Some(footer_at) = bytes.len().checked_sub(64) else {
        return;
    };
    let checksum = Checksum::of(&bytes[footer_at..footer_at + 56]);
    bytes[footer_at + 56..].copy_from_slice(&checksum.to_le_bytes());
}

fn read_everything(bytes: &[u8]) {
    let Ok(segment) = Segment::open(bytes) else {
        return;
    };
    let _ = segment.verify();
    for search in ["", "あ", "東京 a", "abc", "ガ", "都"] {
        for limits in [
            UNLIMITED,
            Limits {
                steps: 100,
                candidates: 10,
            },
        ] {
            let mut search = Search::new(&Query::parse(search));
            let mut found = Vec::new();
            let mut calls = 0;
            while let Ok(true) = search.advance(&[Source::Segment(segment)], limits, &mut found) {
                calls += 1;
                assert!(calls <= segment.len());
            }
            assert!(found.is_sorted_by(|newer, older| newer > older));
        }
    }
    let mut out = Vec::new();
    if let Ok(mut merger) = Merger::new(&[segment]) {
        while let Ok(true) = merger.advance(1000, |id| id % 3 > 0, &mut out) {}
    }
}

fn config() -> ProptestConfig {
    ProptestConfig {
        cases: 192,
        failure_persistence: None,
        ..ProptestConfig::default()
    }
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn 正規化を二回適用しても冪等である(raw in prop_oneof![text(), ".{0,30}"]) {
        let once = normalized(&raw);
        prop_assert_eq!(normalized(&once), once);
    }

    #[test]
    fn 総当たりで調べた結果と一致する(
        docs in docs(700),
        cuts in vec(any::<Index>(), 0..5),
        searches in searches(),
        limits in any_limits(),
        merge_steps in prop_oneof![Just(1), Just(50), Just(usize::MAX)],
        dropped in proptest::option::of(2..5u64),
    ) {
        let is_kept = |id: u64| dropped.is_none_or(|n| !id.is_multiple_of(n));
        let kept: Vec<Doc> = docs.iter().filter(|(id, _)| is_kept(*id)).cloned().collect();
        let parts = split(&docs, &cuts);
        let memories: Vec<MemoryIndex> = parts.iter().map(|part| memory_of(part)).collect();
        let segments: Vec<Vec<u8>> = memories.iter().map(MemoryIndex::to_segment).collect();
        let segments: Vec<&[u8]> = segments.iter().map(Vec::as_slice).collect();
        for bytes in &segments {
            prop_assert_eq!(Segment::open(bytes).unwrap().verify(), Ok(()));
        }
        let half = segments.len() / 2;
        let merged = merge(&segments, merge_steps, |_| true);
        let merged_half = merge(&segments[..half], merge_steps, |_| true);
        let merged_kept = merge(&segments, merge_steps, is_kept);
        let segment = |bytes| Source::Segment(Segment::open(bytes).unwrap());

        let memory_only: Vec<Source> = memories.iter().map(Source::Memory).collect();
        let segments_only: Vec<Source> = segments.iter().map(|bytes| segment(bytes)).collect();
        let mixed: Vec<Source> = (0..segments.len())
            .rev()
            .map(|n| if n < half { segments_only[n] } else { memory_only[n] })
            .collect();
        let partly_merged: Vec<Source> = (memory_only[half..].iter().copied())
            .chain([segment(&merged_half)])
            .collect();
        for (search, picks) in searches {
            let query = Query::parse(&search_from(&docs, &search, &picks));
            let expected = searched_one_by_one(&query, &docs);
            for sources in [
                &memory_only,
                &segments_only,
                &mixed,
                &partly_merged,
                &vec![segment(&merged)],
            ] {
                let at_once = candidates(&query, sources, UNLIMITED);
                prop_assert_eq!(&confirmed(&query, &docs, &at_once), &expected);
                prop_assert_eq!(candidates(&query, sources, limits), at_once);
            }
            let found = candidates(&query, &[segment(&merged_kept)], limits);
            prop_assert_eq!(confirmed(&query, &kept, &found), searched_one_by_one(&query, &kept));
        }
    }

    #[test]
    fn 任意のバイト列を読んでもパニックしない(
        mut bytes in vec(any::<u8>(), 0..600),
        has_header in any::<bool>(),
    ) {
        if has_header {
            let header = MemoryIndex::new().to_segment();
            let len = bytes.len().min(16);
            bytes[..len].copy_from_slice(&header[..len]);
            reseal(&mut bytes);
        }
        read_everything(&bytes);
    }

    #[test]
    fn 一部が破損したセグメントを読んでもパニックしない(
        docs in docs(400),
        changes in vec((any::<Index>(), any::<u8>()), 1..8),
        footer_changes in vec((0..56usize, any::<u8>()), 0..2),
        kept_len in proptest::option::of(any::<Index>()),
    ) {
        let good = segment_of(&docs);
        let mut bytes = good.clone();
        let footer_at = bytes.len() - 64;
        for (at, value) in &changes {
            if footer_at > 16 {
                bytes[16 + at.index(footer_at - 16)] = *value;
            }
        }
        if let Ok(segment) = Segment::open(&bytes)
            && bytes != good
        {
            prop_assert!(segment.verify().is_err());
        }
        read_everything(&bytes);
        for (at, value) in footer_changes {
            bytes[footer_at + at] = value;
        }
        reseal(&mut bytes);
        read_everything(&bytes);
        if let Some(len) = kept_len {
            bytes.truncate(len.index(good.len()));
            read_everything(&bytes);
            reseal(&mut bytes);
            read_everything(&bytes);
        }
    }

    #[test]
    fn id列をエンコードとデコードで復元できる(
        gaps in prop_oneof![
            vec(1..4u32, 1..=BLOCK_LEN),
            vec(prop_oneof![9 => 1..50u32, 1 => 1..20_000_000u32], 1..=BLOCK_LEN),
            vec(Just(1u32 << 31), 1..2),
        ],
    ) {
        let mut block = Block::empty();
        let mut last = 0;
        for gap in &gaps {
            last += gap;
            block.push(last);
        }
        let mut bytes = Vec::new();
        block.encode_after_first(&mut bytes);
        let mut decoded = Block::empty();
        let first = block.values()[0];
        prop_assert!(decoded.decode(first, gaps.len(), &bytes, last + 1).is_some());
        prop_assert_eq!(decoded.values(), block.values());
        prop_assert!(decoded.decode(first, gaps.len(), &bytes, last).is_none());
        bytes.push(0);
        prop_assert!(decoded.decode(first, gaps.len(), &bytes, last + 1).is_none());
    }

    #[test]
    fn 可変長整数とビット単位の整数をエンコードとデコードで復元できる(
        values in vec(any::<u64>(), 0..20),
        width in 0..=64u32,
    ) {
        let mut varints = Vec::new();
        for value in &values {
            push_varint(&mut varints, *value);
        }
        let mut rest = varints.as_slice();
        for value in &values {
            prop_assert_eq!(take_varint(&mut rest), Some(*value));
        }
        prop_assert_eq!(take_varint(&mut rest), None);

        let kept = |value: u64| if width == 64 { value } else { value & ((1 << width) - 1) };
        let mut packed = Vec::new();
        pack_bits(values.iter().copied(), width, &mut packed);
        for (n, value) in values.iter().enumerate() {
            prop_assert_eq!(bits_at(&packed, n * width as usize, width), Some(kept(*value)));
        }
        let end = values.len() * width as usize;
        prop_assert_eq!(bits_at(&packed, end + 8, width.max(1)), None);
    }

    #[test]
    fn チェックサムは分割入力でも同一で_1_箇所の差異を検出する(
        mut bytes in vec(any::<u8>(), 1..200),
        cuts in vec(any::<Index>(), 0..5),
        changed in any::<Index>(),
        bit in 0..8u32,
    ) {
        let whole = Checksum::of(&bytes);
        let mut places: Vec<usize> = cuts.iter().map(|cut| cut.index(bytes.len())).collect();
        places.extend([0, bytes.len()]);
        places.sort_unstable();
        let mut in_parts = Checksum::default();
        for pair in places.windows(2) {
            in_parts.update(&bytes[pair[0]..pair[1]]);
        }
        prop_assert_eq!(in_parts.finish(), whole);
        let at = changed.index(bytes.len());
        bytes[at] ^= 1 << bit;
        prop_assert_ne!(Checksum::of(&bytes), whole);
    }
}
