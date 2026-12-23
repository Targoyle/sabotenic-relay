use proptest::collection::vec;
use proptest::prelude::*;
use sabotenic_proto::{Filter, HyperLogLog, Pubkey, TagFilter};

const REGISTERS: usize = HyperLogLog::REGISTERS;
const HEX_DIGITS: [char; 16] = [
    '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', 'a', 'b', 'c', 'd', 'e', 'f',
];

fn with_digit_at_32(digit: char) -> HyperLogLog {
    let target = format!("{}{digit}{}", "0".repeat(32), "0".repeat(31));
    let filter = Filter {
        tags: vec![TagFilter {
            name: b'e',
            values: vec![target.into_bytes()],
        }],
        ..Filter::default()
    };
    HyperLogLog::for_filters(&[filter]).unwrap()
}

fn split_mix(seed: u64) -> u64 {
    let mut x = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn random_pubkey(n: u64) -> Pubkey {
    let mut out = [0; 32];
    let (words, _) = out.as_chunks_mut::<8>();
    for (domain, word) in (1..).zip(words) {
        *word = split_mix(split_mix(domain) ^ n).to_be_bytes();
    }
    out
}

fn estimate(registers: &[u8; REGISTERS]) -> f64 {
    let m = REGISTERS as f64;
    let sum: f64 = registers.iter().map(|&r| 0.5f64.powi(r.into())).sum();
    let raw = 0.7213 / (1.0 + 1.079 / m) * m * m / sum;
    let empty = registers.iter().filter(|&&r| r == 0).count() as f64;
    if raw <= 2.5 * m && empty > 0.0 {
        m * (m / empty).ln()
    } else {
        raw
    }
}

fn error_rate(estimated: f64, actual: u64) -> f64 {
    (estimated - actual as f64).abs() / actual as f64
}

#[test]
fn 重複のある_3_つのリレーのレジスタを結合した推定値は真の人数に近い() {
    for people in [10, 100, 1_000, 10_000, 100_000] {
        let mut relays = [(); 3].map(|()| with_digit_at_32('0'));
        let mut held = [0; 3];
        for n in 0..people {
            let holders = split_mix(n) % 7 + 1;
            for (at, (relay, held)) in relays.iter_mut().zip(&mut held).enumerate() {
                if holders >> at & 1 == 1 {
                    relay.add(&random_pubkey(n));
                    *held += 1;
                }
            }
        }
        assert!(held.iter().all(|held| *held < people), "{held:?}");
        assert!(held.iter().sum::<u64>() > people * 3 / 2, "{held:?}");

        let mut merged = with_digit_at_32('0');
        for relay in &relays {
            merged.merge(relay.registers());
        }
        let estimated = estimate(merged.registers());
        assert!(
            error_rate(estimated, people) < 0.15,
            "{people} 人に対して {estimated}"
        );
    }
}

#[test]
fn どのオフセットでも推定値は真の人数に近い() {
    for digit in HEX_DIGITS {
        let mut hll = with_digit_at_32(digit);
        for n in 0..5_000 {
            hll.add(&random_pubkey(n));
        }
        let estimated = estimate(hll.registers());
        assert!(error_rate(estimated, 5_000) < 0.2, "{digit}: {estimated}");
    }
}

fn pubkey_with_many_zero_bits() -> impl Strategy<Value = Pubkey> {
    let byte = prop_oneof![3 => Just(0), 1 => 0..4u8, 1 => any::<u8>()];
    vec(byte, 32).prop_map(|bytes| bytes.try_into().unwrap())
}

fn registers_from_bit_text(offset: usize, pubkeys: &[Pubkey]) -> [u8; REGISTERS] {
    let mut registers = [0; REGISTERS];
    for pubkey in pubkeys {
        let bits: String = pubkey.iter().map(|byte| format!("{byte:08b}")).collect();
        let (index, rest) = bits[offset * 8..].split_at(8);
        let register = &mut registers[usize::from_str_radix(index, 2).unwrap()];
        let zeros = rest.find('1').unwrap_or(rest.len());
        *register = (*register).max(zeros as u8 + 1);
    }
    registers
}

proptest! {
    #![proptest_config(ProptestConfig {
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn ビット列の文字列から数える参照実装と一致し_分けて集計して結合しても変わらない(
        digit in 0..16usize,
        pubkeys in vec(pubkey_with_many_zero_bits(), 0..40),
        split_at in any::<prop::sample::Index>(),
    ) {
        let hll_of = |pubkeys: &[Pubkey]| {
            let mut hll = with_digit_at_32(HEX_DIGITS[digit]);
            pubkeys.iter().for_each(|pubkey| hll.add(pubkey));
            hll
        };
        let whole = hll_of(&pubkeys);
        prop_assert_eq!(whole.registers(), &registers_from_bit_text(8 + digit, &pubkeys));

        let (some, others) = pubkeys.split_at(split_at.index(pubkeys.len() + 1));
        let mut merged = hll_of(some);
        merged.merge(hll_of(others).registers());
        prop_assert_eq!(&merged, &whole);
        merged.merge(whole.registers());
        prop_assert_eq!(&merged, &whole);
    }
}
