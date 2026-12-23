use std::hint::black_box;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use criterion::{Criterion, criterion_group, criterion_main};
use sabotenic_geoip::compose::{Composer, RecordSize};
use sabotenic_geoip::{CountryCode, CountryDatabase};

const IPV4_NETWORKS: usize = 200_000;
const IPV6_NETWORKS: usize = 100_000;
const ADDRESSES: usize = 1 << 16;

struct Scattered(u64);

impl Scattered {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mixed = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        let mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        mixed ^ (mixed >> 31)
    }

    fn country(&mut self) -> CountryCode {
        let [first, second, ..] = self.next().to_le_bytes();
        CountryCode::from_letters(&[b'A' + first % 16, b'A' + second % 16]).unwrap()
    }

    fn ipv4(&mut self) -> IpAddr {
        Ipv4Addr::from_bits(self.next() as u32).into()
    }

    fn ipv6(&mut self) -> IpAddr {
        const GLOBAL_UNICAST: u128 = 0b001 << 125;
        let first_64_bits = u128::from(self.next() >> 3) << 64;
        Ipv6Addr::from_bits(GLOBAL_UNICAST | first_64_bits | u128::from(self.next())).into()
    }
}

struct Sample {
    bytes: Vec<u8>,
    known_ipv4: Vec<IpAddr>,
    known_ipv6: Vec<IpAddr>,
    any_ipv4: Vec<IpAddr>,
}

fn sample() -> Sample {
    let mut scattered = Scattered(1);
    let mut composer = Composer::new(RecordSize::Bits24).with_ipv4_aliases();
    let mut known_ipv4 = Vec::new();
    let mut known_ipv6 = Vec::new();
    for _ in 0..IPV4_NETWORKS {
        let address = scattered.ipv4();
        composer = composer.country(address, 24, scattered.country());
        known_ipv4.push(address);
    }
    for _ in 0..IPV6_NETWORKS {
        let address = scattered.ipv6();
        composer = composer.country(address, 48, scattered.country());
        known_ipv6.push(address);
    }
    known_ipv4.truncate(ADDRESSES);
    known_ipv6.truncate(ADDRESSES);
    Sample {
        bytes: composer.compose(),
        known_ipv4,
        known_ipv6,
        any_ipv4: (0..ADDRESSES).map(|_| scattered.ipv4()).collect(),
    }
}

fn lookup(c: &mut Criterion) {
    let sample = sample();
    println!("データベースの大きさ: {} バイト", sample.bytes.len());
    let database = CountryDatabase::open(sample.bytes.as_slice()).unwrap();
    let mut group = c.benchmark_group("lookup");
    for (name, addresses) in [
        ("ipv4_known", &sample.known_ipv4),
        ("ipv6_known", &sample.known_ipv6),
        ("ipv4_any", &sample.any_ipv4),
    ] {
        let mut next = addresses.iter().cycle();
        group.bench_function(name, |b| {
            b.iter(|| {
                let address = next.next().copied();
                address.map(|address| database.country(black_box(address)))
            });
        });
    }
    let mut same = sample.known_ipv4.iter().take(1).cycle();
    group.bench_function("ipv4_same_address", |b| {
        b.iter(|| {
            let address = same.next().copied();
            address.map(|address| database.country(black_box(address)))
        });
    });
    group.finish();

    let mut group = c.benchmark_group("load");
    group.bench_function("open", |b| {
        b.iter(|| CountryDatabase::open(black_box(sample.bytes.as_slice())).map(|_| ()));
    });
    group.sample_size(20);
    group.bench_function("countries", |b| b.iter(|| database.countries()));
    group.finish();
}

criterion_group!(benches, lookup);
criterion_main!(benches);
