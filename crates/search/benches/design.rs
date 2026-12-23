mod common;

use std::{
    cmp::Reverse,
    collections::{BTreeMap, BinaryHeap},
    hint::black_box,
    time::Instant,
};

use common::*;
use sabotenic_search::NormalizedText;

const BLOCK: usize = 128;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Space,
    Symbol,
    Narrow,
    Wide,
}

fn class_of(c: char) -> Class {
    match c {
        _ if c.is_whitespace() => Class::Space,
        '\0'..='\u{7F}' if !c.is_ascii_alphanumeric() => Class::Symbol,
        '、' | '。' | '「' | '」' | '・' | '…' => Class::Symbol,
        '\0'..'\u{590}' if c.is_alphanumeric() => Class::Narrow,
        _ => Class::Wide,
    }
}

#[derive(Clone, Copy)]
struct Scheme {
    name: &'static str,
    narrow: usize,
    wide: usize,
    shorter_everywhere: bool,
}

const SCHEMES: &[Scheme] = &[
    Scheme {
        name: "ja 2 / en 3, short grams everywhere",
        narrow: 3,
        wide: 2,
        shorter_everywhere: true,
    },
    Scheme {
        name: "ja 2 / en 3, short grams at run ends",
        narrow: 3,
        wide: 2,
        shorter_everywhere: false,
    },
    Scheme {
        name: "ja 2 / en 2, short grams everywhere",
        narrow: 2,
        wide: 2,
        shorter_everywhere: true,
    },
    Scheme {
        name: "ja 3 / en 3, short grams everywhere",
        narrow: 3,
        wide: 3,
        shorter_everywhere: true,
    },
    Scheme {
        name: "ja 1 / en 3, short grams everywhere",
        narrow: 3,
        wide: 1,
        shorter_everywhere: true,
    },
    Scheme {
        name: "ja 2 / en 4, short grams everywhere",
        narrow: 4,
        wide: 2,
        shorter_everywhere: true,
    },
];

type Gram = [char; 4];

fn gram_of(chars: &[char]) -> Gram {
    let mut gram = ['\0'; 4];
    gram[..chars.len()].copy_from_slice(chars);
    gram
}

impl Scheme {
    fn longest(&self, class: Class) -> usize {
        match class {
            Class::Space => 0,
            Class::Symbol => 1,
            Class::Narrow => self.narrow,
            Class::Wide => self.wide,
        }
    }

    fn runs(text: &str) -> Vec<(Class, Vec<char>)> {
        let mut runs: Vec<(Class, Vec<char>)> = Vec::new();
        for c in text.chars() {
            let class = class_of(c);
            match runs.last_mut() {
                Some((last, run)) if *last == class => run.push(c),
                _ => runs.push((class, vec![c])),
            }
        }
        runs
    }

    fn grams_of_document(&self, text: &str) -> Vec<Gram> {
        let mut grams = Vec::new();
        for (class, run) in Self::runs(text) {
            let longest = self.longest(class);
            for at in 0..run.len() {
                let most = longest.min(run.len() - at);
                let least = if self.shorter_everywhere { 1 } else { most };
                for len in least..=most {
                    if len > 0 {
                        grams.push(gram_of(&run[at..at + len]));
                    }
                }
            }
        }
        grams.sort_unstable();
        grams.dedup();
        grams
    }

    fn grams_of_term(&self, term: &str) -> Vec<Gram> {
        let mut grams = Vec::new();
        for (class, run) in Self::runs(term) {
            let len = self.longest(class).min(run.len()).max(1);
            grams.extend(run.windows(len).map(gram_of));
        }
        grams.sort_unstable();
        grams.dedup();
        grams
    }
}

type Lists = BTreeMap<Gram, Vec<u32>>;

fn build(scheme: &Scheme, texts: &[NormalizedText]) -> Lists {
    let mut lists = Lists::new();
    for (n, text) in (0..).zip(texts) {
        for gram in scheme.grams_of_document(text.as_str()) {
            lists.entry(gram).or_default().push(n);
        }
    }
    lists
}

fn varint_len(value: u32) -> usize {
    (32 - (value | 1).leading_zeros() as usize).div_ceil(7)
}

fn gaps(list: &[u32]) -> Vec<u32> {
    let mut before = None;
    list.iter()
        .map(|&n| {
            let gap = before.map_or(n, |before| n - before - 1);
            before = Some(n);
            gap
        })
        .collect()
}

fn width_of(gaps: &[u32]) -> usize {
    32 - gaps.iter().fold(0, |all, gap| all | gap).leading_zeros() as usize
}

fn rice_bytes(gaps: &[u32]) -> usize {
    let bits = (0..24).map(|k| {
        gaps.iter()
            .map(|gap| (*gap >> k) as usize + 1 + k)
            .sum::<usize>()
    });
    1 + bits.min().unwrap_or(0).div_ceil(8)
}

fn packed_bytes(gaps: &[u32]) -> usize {
    1 + (gaps.len() * width_of(gaps)).div_ceil(8)
}

#[derive(Default)]
struct Sizes {
    varint: usize,
    packed: usize,
    rice: usize,
    packed_or_bitmap: usize,
    skips: usize,
}

fn sizes(lists: &Lists) -> Sizes {
    let mut sum = Sizes::default();
    for list in lists.values() {
        let gaps = gaps(list);
        sum.varint += gaps.iter().map(|gap| varint_len(*gap)).sum::<usize>();
        for (values, gaps) in list.chunks(BLOCK).zip(gaps.chunks(BLOCK)) {
            let first = varint_len(gaps[0]);
            if gaps.len() == 1 {
                sum.packed += first;
                sum.rice += first;
                sum.packed_or_bitmap += first;
                continue;
            }
            let packed = first + packed_bytes(&gaps[1..]);
            let span = (values[values.len() - 1] - values[0]) as usize;
            sum.packed += packed;
            sum.rice += first + rice_bytes(&gaps[1..]);
            sum.packed_or_bitmap += packed.min(first + 1 + span.div_ceil(8));
        }
        if list.len() > BLOCK {
            sum.skips += list.len().div_ceil(BLOCK) * 8;
        }
    }
    sum
}

fn compare_sizes(texts: &[NormalizedText]) {
    println!(
        "{:<38} {:>9} {:>9} {:>8} {:>8} {:>8} {:>8} {:>8}",
        "bytes per document", "postings", "grams", "varint", "packed", "rice", "bitmap", "skips"
    );
    for scheme in SCHEMES {
        let lists = build(scheme, texts);
        let docs = texts.len() as f64;
        let postings: usize = lists.values().map(Vec::len).sum();
        let sizes = sizes(&lists);
        let per_doc = |bytes: usize| bytes as f64 / docs;
        println!(
            "{:<38} {:>9.1} {:>9} {:>8.1} {:>8.1} {:>8.1} {:>8.1} {:>8.1}",
            scheme.name,
            per_doc(postings),
            lists.len(),
            per_doc(sizes.varint),
            per_doc(sizes.packed),
            per_doc(sizes.rice),
            per_doc(sizes.packed_or_bitmap),
            per_doc(sizes.skips),
        );
    }
}

struct Codec {
    name: &'static str,
    encode: fn(&[u32], &mut Vec<u8>),
    decode: fn(&[u8], &mut [u32]) -> usize,
}

const CODECS: &[Codec] = &[
    Codec {
        name: "varint",
        encode: encode_varint,
        decode: decode_varint,
    },
    Codec {
        name: "packed",
        encode: encode_packed,
        decode: decode_packed,
    },
    Codec {
        name: "rice",
        encode: encode_rice,
        decode: decode_rice,
    },
];

fn encode_varint(gaps: &[u32], out: &mut Vec<u8>) {
    for &gap in gaps {
        let mut left = gap;
        while left >= 0x80 {
            out.push(left as u8 | 0x80);
            left >>= 7;
        }
        out.push(left as u8);
    }
}

fn decode_varint(bytes: &[u8], gaps: &mut [u32]) -> usize {
    let mut at = 0;
    for gap in gaps {
        let (mut value, mut shift) = (0, 0);
        loop {
            let byte = bytes[at];
            at += 1;
            value |= u32::from(byte & 0x7F) << shift;
            shift += 7;
            if byte < 0x80 {
                break;
            }
        }
        *gap = value;
    }
    at
}

fn pack(gaps: &[u32], width: usize, out: &mut Vec<u8>) {
    let (mut pending, mut bits) = (0u64, 0);
    for &gap in gaps {
        pending |= (u64::from(gap) & ((1 << width) - 1)) << bits;
        bits += width;
        while bits >= 8 {
            out.push(pending as u8);
            pending >>= 8;
            bits -= 8;
        }
    }
    if bits > 0 {
        out.push(pending as u8);
    }
}

fn unpack(bytes: &[u8], width: usize, gaps: &mut [u32]) -> usize {
    let len = (gaps.len() * width).div_ceil(8);
    let mut padded = [0; BLOCK * 4 + 8];
    padded[..len].copy_from_slice(&bytes[..len]);
    let mask = (1u64 << width) - 1;
    for (n, gap) in gaps.iter_mut().enumerate() {
        let bit = n * width;
        let word: [u8; 8] = padded[bit / 8..bit / 8 + 8].try_into().unwrap();
        *gap = (u64::from_le_bytes(word) >> (bit % 8) & mask) as u32;
    }
    len
}

fn encode_packed(gaps: &[u32], out: &mut Vec<u8>) {
    let width = width_of(gaps);
    out.push(width as u8);
    pack(gaps, width, out);
}

fn decode_packed(bytes: &[u8], gaps: &mut [u32]) -> usize {
    1 + unpack(&bytes[1..], bytes[0] as usize, gaps)
}

fn encode_rice(gaps: &[u32], out: &mut Vec<u8>) {
    let bits = |k: &usize| {
        gaps.iter()
            .map(|gap| (*gap >> k) as usize + 1 + k)
            .sum::<usize>()
    };
    let width = width_of(gaps);
    let k = (width.saturating_sub(5)..=width)
        .min_by_key(bits)
        .unwrap_or(0);
    out.push(k as u8);
    pack(gaps, k, out);
    let (mut byte, mut at) = (0u8, 0);
    for gap in gaps {
        for _ in 0..gap >> k {
            at += 1;
            if at == 8 {
                out.push(byte);
                (byte, at) = (0, 0);
            }
        }
        byte |= 1 << at;
        at += 1;
        if at == 8 {
            out.push(byte);
            (byte, at) = (0, 0);
        }
    }
    if at > 0 {
        out.push(byte);
    }
}

fn decode_rice(bytes: &[u8], gaps: &mut [u32]) -> usize {
    let k = bytes[0];
    let mut at = 1 + unpack(&bytes[1..], k as usize, gaps);
    let (mut n, mut before) = (0, -1i64);
    let mut base = 0;
    while n < gaps.len() {
        let mut padded = [0; 8];
        let len = (bytes.len() - at).min(8);
        padded[..len].copy_from_slice(&bytes[at..at + len]);
        let mut word = u64::from_le_bytes(padded);
        while word != 0 && n < gaps.len() {
            let one = base + i64::from(word.trailing_zeros());
            gaps[n] |= ((one - before - 1) as u32) << k;
            before = one;
            word &= word - 1;
            n += 1;
        }
        if n < gaps.len() {
            at += 8;
            base += 64;
        } else {
            at += (before - base) as usize / 8 + 1;
        }
    }
    at
}

fn compare_codecs(lists: &Lists) {
    println!(
        "\n{:<8} {:>14} {:>14}",
        "codec", "bytes/posting", "read ns/posting"
    );
    let blocks: Vec<Vec<u32>> = (lists.values())
        .flat_map(|list| {
            let gaps = gaps(list);
            (gaps.chunks(BLOCK))
                .filter(|block| block.len() == BLOCK)
                .map(<[u32]>::to_vec)
                .collect::<Vec<_>>()
        })
        .collect();
    for codec in CODECS {
        let mut bytes = Vec::new();
        for block in &blocks {
            (codec.encode)(block, &mut bytes);
        }
        let mut gaps = [0; BLOCK];
        let mut fastest = f64::MAX;
        for _ in 0..5 {
            let started = Instant::now();
            let mut at = 0;
            for block in &blocks {
                gaps.fill(0);
                at += (codec.decode)(&bytes[at..], &mut gaps);
                debug_assert_eq!(&gaps, block.as_slice());
                black_box(&mut gaps);
            }
            assert_eq!(at, bytes.len());
            fastest = fastest.min(started.elapsed().as_secs_f64());
        }
        let postings = (blocks.len() * BLOCK) as f64;
        println!(
            "{:<8} {:>14.3} {:>14.2}",
            codec.name,
            bytes.len() as f64 / postings,
            fastest * 1e9 / postings
        );
    }
}

fn intersect(lists: &Lists, grams: &[Gram]) -> Vec<u32> {
    let mut found: Vec<&Vec<u32>> = Vec::new();
    for gram in grams {
        match lists.get(gram) {
            Some(list) => found.push(list),
            None => return Vec::new(),
        }
    }
    found.sort_by_key(|list| list.len());
    let (first, rest) = found.split_first().expect("検索語に n-gram がある");
    (first.iter().copied())
        .filter(|n| rest.iter().all(|list| list.binary_search(n).is_ok()))
        .collect()
}

const TERMS: &[&str] = &[
    "東京都",
    "機械学習",
    "人工知能",
    "ありがとう",
    "かもしれない",
    "タイムライン",
    "ビットコイン",
    "楽しん",
    "relay",
    "bitcoin",
    "lightning",
    "question",
    "work",
    "image",
];

fn compare_wrong_candidates(texts: &[NormalizedText]) {
    println!("\n{:<38} candidates, wrong", "");
    for scheme in SCHEMES.iter().filter(|scheme| scheme.shorter_everywhere) {
        let lists = build(scheme, texts);
        print!("{:<38}", scheme.name);
        for term in TERMS {
            let candidates = intersect(&lists, &scheme.grams_of_term(term));
            let wrong = (candidates.iter())
                .filter(|&&n| !texts[n as usize].as_str().contains(term))
                .count();
            print!(" {term} {} {wrong},", candidates.len());
        }
        println!();
    }
}

fn newest_of_union(lists: &[&Vec<u32>], wanted: usize) -> Vec<u32> {
    let mut heap: BinaryHeap<(u32, Reverse<usize>, usize)> = (lists.iter().enumerate())
        .filter_map(|(n, list)| Some((*list.last()?, Reverse(n), list.len() - 1)))
        .collect();
    let mut newest = Vec::new();
    while let Some((value, Reverse(n), at)) = heap.pop() {
        if newest.last() != Some(&value) {
            if newest.len() == wanted {
                break;
            }
            newest.push(value);
        }
        if let Some(before) = at.checked_sub(1) {
            heap.push((lists[n][before], Reverse(n), before));
        }
    }
    newest
}

fn compare_short_terms(texts: &[NormalizedText]) {
    println!(
        "\n{:<6} {:>8} {:>10} {:>14} {:>14}",
        "term", "matches", "lists", "union 100", "one list 100"
    );
    let everywhere = build(&SCHEMES[0], texts);
    let at_ends = build(&SCHEMES[1], texts);
    for term in [
        "猫", "駅", "日", "の", "い", "ン", "😀", "ai", "pc", "go", "a",
    ] {
        let chars: Vec<char> = term.chars().collect();
        let (from, mut to) = (gram_of(&chars), gram_of(&chars));
        to[chars.len()..].fill(char::MAX);
        let started = Instant::now();
        let lists: Vec<&Vec<u32>> = at_ends.range(from..=to).map(|(_, list)| list).collect();
        let newest = black_box(newest_of_union(&lists, 100));
        let union = started.elapsed();
        let started = Instant::now();
        let list = everywhere.get(&from).map_or(&[][..], Vec::as_slice);
        let direct: Vec<u32> = list.iter().rev().take(100).copied().collect();
        let one_list = started.elapsed();
        assert_eq!(newest, black_box(direct));
        println!(
            "{term:<6} {:>8} {:>10} {:>14.1?} {:>14.1?}",
            list.len(),
            lists.len(),
            union,
            one_list
        );
    }
}

fn main() {
    let corpus = Corpus::new(SEED);
    for n in 0..5 {
        println!("{:?}", corpus.post(n));
    }
    for docs in wanted_docs() {
        let raw: Vec<String> = (0..docs).map(|n| corpus.post(n)).collect();
        let bytes: usize = raw.iter().map(String::len).sum();
        let chars: usize = raw.iter().map(|text| text.chars().count()).sum();
        println!(
            "\n{docs} documents, {:.1} bytes and {:.1} characters per document",
            bytes as f64 / docs as f64,
            chars as f64 / docs as f64
        );
        let texts: Vec<NormalizedText> = raw.iter().map(|text| NormalizedText::new(text)).collect();
        compare_sizes(&texts);
        compare_codecs(&build(&SCHEMES[0], &texts));
        compare_wrong_candidates(&texts);
        compare_short_terms(&texts);
    }
}
