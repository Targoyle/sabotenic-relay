#![allow(dead_code)]

use sabotenic_proto::{Event, Filter, Pubkey, TagFilter};

pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    pub fn log_uniform(&mut self, max: u64) -> u64 {
        let unit = (self.next() >> 11) as f64 / (1u64 << 53) as f64;
        (((max + 1) as f64).powf(unit) as u64).clamp(1, max)
    }

    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len() as u64) as usize]
    }
}

pub fn bytes32(space: u64, n: u64) -> [u8; 32] {
    let mut rng = Rng::new(space << 48 ^ n);
    let mut bytes = [0; 32];
    for chunk in bytes.chunks_mut(8) {
        chunk.copy_from_slice(&rng.next().to_le_bytes());
    }
    bytes
}

pub const AUTHORS: u64 = 100_000;

pub fn author(rank: u64) -> Pubkey {
    bytes32(1, rank)
}

pub fn hex(bytes: &[u8; 32]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

const FEED_KINDS: &[&[u16]] = &[
    &[1],
    &[1, 6],
    &[1, 6],
    &[1, 6, 16, 1111, 30023],
    &[
        1, 6, 16, 20, 21, 22, 1063, 1068, 1111, 1222, 9802, 30023, 30311,
    ],
    &[0, 3, 10002],
];

pub fn feed(rng: &mut Rng, len: u64) -> Filter {
    Filter {
        authors: Some((0..len).map(|_| author(rng.log_uniform(AUTHORS))).collect()),
        kinds: Some(rng.pick(FEED_KINDS).to_vec()),
        ..Default::default()
    }
}

pub fn single_tag(name: u8, value: &[u8; 32], kinds: &[u16]) -> Filter {
    Filter {
        kinds: Some(kinds.to_vec()),
        tags: vec![TagFilter {
            name,
            values: vec![hex(value).into_bytes()],
        }],
        since: Some(1_700_000_000),
        ..Default::default()
    }
}

pub fn mentions(rng: &mut Rng) -> Filter {
    let me = author(rng.below(AUTHORS) + 1);
    single_tag(b'p', &me, &[1, 6, 7, 1111, 9735])
}

pub fn thread(rng: &mut Rng) -> Filter {
    let root = bytes32(2, rng.log_uniform(1_000_000));
    single_tag(b'e', &root, &[1, 6, 7, 1111, 9735])
}

pub fn short_tags(rng: &mut Rng, len: u64) -> Filter {
    Filter {
        tags: vec![TagFilter {
            name: b't',
            values: (0..len)
                .map(|_| format!("{:06x}", rng.below(1 << 24)).into_bytes())
                .collect(),
        }],
        ..Default::default()
    }
}

pub fn numbered_tag(numbers: impl Iterator<Item = u64>) -> TagFilter {
    TagFilter {
        name: b't',
        values: numbers.map(|n| format!("v{n}").into_bytes()).collect(),
    }
}

pub fn numbered_event(author: Pubkey, numbers: impl Iterator<Item = u64>) -> Event {
    Event {
        tags: numbers
            .map(|n| vec!["t".to_string(), format!("v{n}")])
            .collect(),
        ..event(author, 1, &[])
    }
}

pub fn values_in(filter: &Filter) -> usize {
    filter.ids.as_ref().map_or(0, Vec::len)
        + filter.authors.as_ref().map_or(0, Vec::len)
        + filter.kinds.as_ref().map_or(0, Vec::len)
        + filter
            .tags
            .iter()
            .map(|tag| tag.values.len())
            .sum::<usize>()
}

pub fn by_ids(rng: &mut Rng) -> Filter {
    let len = 1 + rng.below(5);
    Filter {
        ids: Some((0..len).map(|_| bytes32(3, rng.next())).collect()),
        ..Default::default()
    }
}

pub fn global(rng: &mut Rng) -> Filter {
    let kinds: &[u16] = match rng.below(10) {
        0 => &[1],
        1..4 => &[30311],
        4..7 => &[24133, 24134],
        _ => &[1984],
    };
    Filter {
        kinds: Some(kinds.to_vec()),
        ..Default::default()
    }
}

pub fn population(n: u32) -> Vec<Filter> {
    let mut rng = Rng::new(7);
    (0..n)
        .map(|_| match rng.below(100) {
            0..45 => {
                let len = rng.log_uniform(1000);
                feed(&mut rng, len)
            }
            45..70 => mentions(&mut rng),
            70..90 => thread(&mut rng),
            90..99 => by_ids(&mut rng),
            _ => global(&mut rng),
        })
        .collect()
}

pub fn event(author: Pubkey, kind: u16, tags: &[(&str, [u8; 32])]) -> Event {
    Event {
        id: bytes32(4, u64::from(kind)),
        pubkey: author,
        created_at: 1_800_000_000,
        kind,
        tags: tags
            .iter()
            .map(|(name, value)| vec![name.to_string(), hex(value)])
            .collect(),
        content: String::new(),
        sig: [0; 64],
    }
}

pub fn incoming(rng: &mut Rng) -> Event {
    let writer = match rng.below(2) {
        0 => author(rng.log_uniform(AUTHORS)),
        _ => author(rng.below(AUTHORS) + 1),
    };
    let kind = *rng.pick(&[1, 1, 1, 7, 7, 7, 7, 6, 9735, 0, 30023, 20001]);
    let mut tags = Vec::new();
    if kind != 0 {
        for _ in 0..rng.below(3) {
            tags.push(("e", bytes32(2, rng.log_uniform(1_000_000))));
        }
        for _ in 0..rng.below(5) {
            tags.push(("p", author(rng.log_uniform(AUTHORS))));
        }
        tags.push(("t", bytes32(5, rng.below(1000))));
    }
    let mut ev = event(writer, kind, &tags);
    ev.id = bytes32(6, rng.next());
    ev
}
