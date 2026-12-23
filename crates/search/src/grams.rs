const CHAR_BITS: u32 = 21;
const CHAR_MASK: u64 = (1 << CHAR_BITS) - 1;
const LONGEST_GRAM: usize = 3;
const LEAST_ROOM_AFTER_DEDUP: usize = 1024;

pub const MAX_GRAMS_PER_DOCUMENT: usize = 16_384;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Gram(u64);

impl Gram {
    pub(crate) fn from_chars(chars: [u32; 3]) -> Option<Self> {
        let [a, b, c] = chars.map(u64::from);
        let fits = a <= CHAR_MASK && b <= CHAR_MASK && c <= CHAR_MASK;
        fits.then_some(Self(a << (2 * CHAR_BITS) | b << CHAR_BITS | c))
    }

    pub(crate) fn chars(self) -> [u32; 3] {
        [2 * CHAR_BITS, CHAR_BITS, 0].map(|shift| (self.0 >> shift & CHAR_MASK) as u32)
    }

    pub(crate) fn from_bits(bits: u64) -> Option<Self> {
        (bits >> (3 * CHAR_BITS) == 0).then_some(Self(bits))
    }

    pub(crate) fn bits(self) -> u64 {
        self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Class {
    Space,
    Symbol,
    Narrow,
    Wide,
}

const FIRST_CHAR_AFTER_NARROW_SCRIPTS: char = '\u{590}';

impl Class {
    fn of(c: char) -> Self {
        match c {
            'a'..='z' | '0'..='9' => Self::Narrow,
            _ if c.is_whitespace() => Self::Space,
            '\0'..='\u{7F}' if !c.is_ascii_alphanumeric() => Self::Symbol,
            '、' | '。' | '「' | '」' | '・' | '…' => Self::Symbol,
            _ if c < FIRST_CHAR_AFTER_NARROW_SCRIPTS && c.is_alphanumeric() => Self::Narrow,
            _ => Self::Wide,
        }
    }

    fn longest_gram(self) -> usize {
        match self {
            Self::Space => 0,
            Self::Symbol => 1,
            Self::Wide => 2,
            Self::Narrow => LONGEST_GRAM,
        }
    }
}

struct Run {
    class: Class,
    len: usize,
    last_chars: u64,
}

impl Run {
    fn new() -> Self {
        Self {
            class: Class::Space,
            len: 0,
            last_chars: 0,
        }
    }

    fn continues_with(&self, class: Class) -> bool {
        self.len > 0 && self.class == class
    }

    fn push(&mut self, class: Class, c: char) {
        if !self.continues_with(class) {
            *self = Self {
                class,
                len: 0,
                last_chars: 0,
            };
        }
        self.len += 1;
        self.last_chars = self.last_chars << CHAR_BITS | u64::from(u32::from(c));
    }

    fn longest_gram(&self) -> usize {
        self.class.longest_gram().min(self.len)
    }

    fn last_gram(&self, len: usize) -> Gram {
        let unused_bits = (3 - len as u32) * CHAR_BITS;
        let kept = (1 << (3 * CHAR_BITS)) - 1;
        Gram(self.last_chars << unused_bits & kept)
    }
}

pub(crate) fn collect_document_grams(text: &str, grams: &mut Vec<Gram>) {
    grams.clear();
    let mut run = Run::new();
    for c in text.chars() {
        if grams.len() > MAX_GRAMS_PER_DOCUMENT - LONGEST_GRAM {
            sort_and_dedup(grams);
            if grams.len() > MAX_GRAMS_PER_DOCUMENT - LEAST_ROOM_AFTER_DEDUP {
                return;
            }
        }
        run.push(Class::of(c), c);
        grams.extend((1..=run.longest_gram()).map(|len| run.last_gram(len)));
    }
    sort_and_dedup(grams);
}

fn sort_and_dedup(grams: &mut Vec<Gram>) {
    grams.sort_unstable();
    grams.dedup();
}

pub(crate) fn collect_term_grams(term: &str, grams: &mut Vec<Gram>) {
    let mut run = Run::new();
    for c in term.chars() {
        let class = Class::of(c);
        if !run.continues_with(class) {
            push_short_run(&run, grams);
        }
        run.push(class, c);
        if run.len >= class.longest_gram() && class != Class::Space {
            grams.push(run.last_gram(class.longest_gram()));
        }
    }
    push_short_run(&run, grams);
}

fn push_short_run(run: &Run, grams: &mut Vec<Gram>) {
    if run.len > 0 && run.len < run.class.longest_gram() {
        grams.push(run.last_gram(run.len));
    }
}
