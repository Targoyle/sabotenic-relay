const HALF_WIDTH_KANA_START: u32 = 0xFF61;

const FULL_WIDTH_KANA: [char; 61] = [
    '。', '「', '」', '、', '・', 'ヲ', 'ァ', 'ィ', 'ゥ', 'ェ', 'ォ', 'ャ', 'ュ', 'ョ', 'ッ', 'ー',
    'ア', 'イ', 'ウ', 'エ', 'オ', 'カ', 'キ', 'ク', 'ケ', 'コ', 'サ', 'シ', 'ス', 'セ', 'ソ', 'タ',
    'チ', 'ツ', 'テ', 'ト', 'ナ', 'ニ', 'ヌ', 'ネ', 'ノ', 'ハ', 'ヒ', 'フ', 'ヘ', 'ホ', 'マ', 'ミ',
    'ム', 'メ', 'モ', 'ヤ', 'ユ', 'ヨ', 'ラ', 'リ', 'ル', 'レ', 'ロ', 'ワ', 'ン',
];

const FULL_WIDTH_ASCII_OFFSET: u32 = 0xFF01 - 0x21;

const VOICED_MARK: char = '\u{309B}';
const SEMI_VOICED_MARK: char = '\u{309C}';

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NormalizedText {
    text: String,
}

impl NormalizedText {
    pub fn new(raw: &str) -> Self {
        let mut normalized = Self::default();
        normalized.set(raw);
        normalized
    }

    pub fn set(&mut self, raw: &str) {
        self.text.clear();
        self.text.reserve(raw.len());
        for c in raw.chars() {
            push_normalized(&mut self.text, c);
        }
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }
}

fn push_normalized(out: &mut String, c: char) {
    match c {
        '\0'..='\u{7F}' => out.push(c.to_ascii_lowercase()),
        '\u{3000}' => out.push(' '),
        '\u{301C}' => out.push('~'),
        '\u{FF01}'..='\u{FF5E}' => {
            let ascii = char::from_u32(c as u32 - FULL_WIDTH_ASCII_OFFSET).unwrap_or(c);
            out.push(ascii.to_ascii_lowercase());
        }
        '\u{FF61}'..='\u{FF9D}' => {
            let kana = FULL_WIDTH_KANA.get((c as u32 - HALF_WIDTH_KANA_START) as usize);
            out.push(kana.copied().unwrap_or(c));
        }
        '\u{3099}' | '\u{309B}' | '\u{FF9E}' => push_mark(out, VOICED_MARK, voiced),
        '\u{309A}' | '\u{309C}' | '\u{FF9F}' => push_mark(out, SEMI_VOICED_MARK, semi_voiced),
        '\u{FE00}'..='\u{FE0F}' | '\u{E0100}'..='\u{E01EF}' => {}
        'ς' => out.push('σ'),
        _ => out.extend(c.to_lowercase()),
    }
}

fn push_mark(out: &mut String, mark: char, join: fn(char) -> Option<char>) {
    match out.chars().next_back().and_then(join) {
        Some(joined) => {
            out.pop();
            out.push(joined);
        }
        None => out.push(mark),
    }
}

fn voiced(base: char) -> Option<char> {
    match base {
        'う' => Some('ゔ'),
        'ウ' => Some('ヴ'),
        'ワ' => Some('ヷ'),
        'ヰ' => Some('ヸ'),
        'ヱ' => Some('ヹ'),
        'ヲ' => Some('ヺ'),
        'か' | 'き' | 'く' | 'け' | 'こ' | 'さ' | 'し' | 'す' | 'せ' | 'そ' | 'た' | 'ち'
        | 'つ' | 'て' | 'と' | 'は' | 'ひ' | 'ふ' | 'へ' | 'ほ' | 'ゝ' | 'カ' | 'キ' | 'ク'
        | 'ケ' | 'コ' | 'サ' | 'シ' | 'ス' | 'セ' | 'ソ' | 'タ' | 'チ' | 'ツ' | 'テ' | 'ト'
        | 'ハ' | 'ヒ' | 'フ' | 'ヘ' | 'ホ' | 'ヽ' => char::from_u32(base as u32 + 1),
        _ => None,
    }
}

fn semi_voiced(base: char) -> Option<char> {
    match base {
        'は' | 'ひ' | 'ふ' | 'へ' | 'ほ' | 'ハ' | 'ヒ' | 'フ' | 'ヘ' | 'ホ' => {
            char::from_u32(base as u32 + 2)
        }
        _ => None,
    }
}
