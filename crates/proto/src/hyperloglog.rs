use sha2::{Digest, Sha256};

use crate::event::Pubkey;
use crate::filter::Filter;
use crate::hex;

const FIRST_OFFSET: u8 = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HyperLogLog {
    offset: u8,
    registers: [u8; HyperLogLog::REGISTERS],
}

impl HyperLogLog {
    pub const REGISTERS: usize = 256;

    pub fn for_filters(filters: &[Filter]) -> Option<Self> {
        let [filter] = filters else {
            return None;
        };
        let [target] = filter.tags.first()?.values.as_slice() else {
            return None;
        };
        Some(Self {
            offset: offset_for(target),
            registers: [0; Self::REGISTERS],
        })
    }

    pub fn add(&mut self, pubkey: &Pubkey) {
        let from_offset = pubkey.get(usize::from(self.offset)..);
        let Some((&index, after_index)) = from_offset.and_then(<[u8]>::split_first) else {
            return;
        };
        let rank = leading_zero_bits(after_index).saturating_add(1);
        let register = &mut self.registers[usize::from(index)];
        *register = rank.max(*register);
    }

    pub fn merge(&mut self, registers: &[u8; Self::REGISTERS]) {
        for (register, other) in self.registers.iter_mut().zip(registers) {
            *register = (*other).max(*register);
        }
    }

    pub fn registers(&self) -> &[u8; Self::REGISTERS] {
        &self.registers
    }
}

fn offset_for(target: &[u8]) -> u8 {
    let key: [u8; 32] = hex::decode(target)
        .or_else(|| pubkey_in_address(target))
        .unwrap_or_else(|| Sha256::digest(target).into());
    let hex_digit_at_32 = key[16] >> 4;
    FIRST_OFFSET + hex_digit_at_32
}

fn pubkey_in_address(target: &[u8]) -> Option<Pubkey> {
    let mut parts = target.splitn(3, |byte| *byte == b':');
    let (kind, pubkey, _d_tag) = (parts.next()?, parts.next()?, parts.next()?);
    if !kind.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(kind).ok()?.parse::<u16>().ok()?;
    hex::decode(pubkey)
}

fn leading_zero_bits(bytes: &[u8]) -> u8 {
    let zero_bytes = bytes.iter().take_while(|byte| **byte == 0).count();
    let in_next_byte = bytes.get(zero_bytes).map_or(0, |byte| byte.leading_zeros());
    let bits = zero_bytes.saturating_mul(8) + in_next_byte as usize;
    u8::try_from(bits).unwrap_or(u8::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filter::TagFilter;

    const ID: &str = "00000000000000000000000000000000a0000000000000000000000000000000";

    fn tag(name: u8, values: &[&str]) -> TagFilter {
        TagFilter {
            name,
            values: values
                .iter()
                .map(|value| value.as_bytes().to_vec())
                .collect(),
        }
    }

    fn by_tags(tags: Vec<TagFilter>) -> Filter {
        Filter {
            tags,
            ..Filter::default()
        }
    }

    fn offset(filters: &[Filter]) -> Option<u8> {
        HyperLogLog::for_filters(filters).map(|hll| hll.offset)
    }

    fn offset_of_value(value: &str) -> u8 {
        offset(&[by_tags(vec![tag(b't', &[value])])]).unwrap()
    }

    fn at_offset_8() -> HyperLogLog {
        let target = "0".repeat(64);
        HyperLogLog::for_filters(&[by_tags(vec![tag(b'e', &[&target])])]).unwrap()
    }

    fn set(hll: &HyperLogLog) -> Vec<(usize, u8)> {
        let registers = hll.registers().iter().copied().enumerate();
        registers.filter(|(_, rank)| *rank != 0).collect()
    }

    #[test]
    fn オフセットは_16_進数の_32_文字目に_8_を足した値になる() {
        for (digit, expected) in "0123456789abcdef".chars().zip(8..) {
            let target = format!("{}{digit}{}", "f".repeat(32), "f".repeat(31));
            assert_eq!(offset_of_value(&target), expected, "{digit}");
        }
        let differs_from_neighbors = format!("{}959{}", "0".repeat(31), "0".repeat(30));
        assert_eq!(offset_of_value(&differs_from_neighbors), 8 + 5);
    }

    #[test]
    fn アドレスは公開鍵の部分だけでオフセットが決まる() {
        for address in [
            format!("30023:{ID}:article"),
            format!("30023:{ID}:"),
            format!("0:{ID}:a:b:c"),
            format!("65535:{ID}:日本語"),
        ] {
            assert_eq!(offset_of_value(&address), 18, "{address}");
        }
    }

    #[test]
    fn それ以外の文字列は_sha256_の_16_進数でオフセットが決まる() {
        for (text, digit_at_32) in [("", 0x2), ("nostr", 0x4), ("abc", 0xb)] {
            assert_eq!(offset_of_value(text), 8 + digit_at_32, "{text:?}");
        }
        for text in [
            "A".repeat(64),
            ID[1..].to_owned(),
            format!("{ID}0"),
            format!("30023:{ID}"),
            format!("30023:{}:x", &ID[1..]),
            format!("x:{ID}:x"),
            format!(":{ID}:x"),
            format!("+1:{ID}:x"),
            format!("65536:{ID}:x"),
        ] {
            let hash = hex::encode(&Sha256::digest(&text));
            let digit_at_32 = u8::from_str_radix(&hash[32..33], 16).unwrap();
            assert_eq!(offset_of_value(&text), 8 + digit_at_32, "{text}");
        }
    }

    #[test]
    fn 最初のタグ条件に値が_1_つある単一のフィルターだけを対象にする() {
        let single = by_tags(vec![tag(b'e', &[ID])]);
        assert_eq!(offset(std::slice::from_ref(&single)), Some(18));
        let narrowed = Filter {
            authors: Some(vec![[1; 32]]),
            kinds: Some(vec![7]),
            since: Some(1),
            until: Some(2),
            limit: Some(3),
            ..single.clone()
        };
        assert_eq!(offset(&[narrowed]), Some(18));
        let other = "f".repeat(64);
        let two_tags = by_tags(vec![tag(b'p', &[&other]), tag(b'e', &[ID, &other])]);
        assert_eq!(
            offset(&[two_tags]),
            Some(23),
            "先に書かれたタグ条件で決まる"
        );

        for filters in [
            vec![],
            vec![Filter::default()],
            vec![Filter {
                authors: Some(vec![[1; 32]]),
                kinds: Some(vec![7]),
                ..Filter::default()
            }],
            vec![by_tags(vec![tag(b'e', &[])])],
            vec![by_tags(vec![tag(b'e', &[ID, &other])])],
            vec![by_tags(vec![tag(b'e', &[ID, &other]), tag(b'p', &[ID])])],
            vec![single.clone(), single],
        ] {
            assert_eq!(offset(&filters), None, "{filters:?}");
        }
    }

    #[test]
    fn 手計算したレジスタの位置と値に一致する() {
        let mut hll = at_offset_8();
        assert_eq!(set(&hll), []);

        let mut pubkey = [0xff; 32];
        pubkey[8] = 0x2a;
        hll.add(&pubkey);
        assert_eq!(set(&hll), [(0x2a, 1)]);

        pubkey[9] = 0b0001_0000;
        hll.add(&pubkey);
        assert_eq!(set(&hll), [(0x2a, 4)]);

        pubkey[9] = 0b0100_0000;
        hll.add(&pubkey);
        assert_eq!(set(&hll), [(0x2a, 4)], "小さい値では上書きしない");

        pubkey[8] = 0xff;
        pubkey[9..11].copy_from_slice(&[0, 0b0000_0001]);
        hll.add(&pubkey);
        assert_eq!(set(&hll), [(0x2a, 4), (0xff, 16)]);

        hll.add(&[0; 32]);
        assert_eq!(set(&hll), [(0, 23 * 8 + 1), (0x2a, 4), (0xff, 16)]);
    }

    #[test]
    fn オフセットが最大のときは最後の_8_バイトを数える() {
        let mut hll = HyperLogLog::for_filters(&[by_tags(vec![tag(b'e', &[&"f".repeat(64)])])]);
        let hll = hll.as_mut().unwrap();
        let mut pubkey = [0xff; 32];
        pubkey[23] = 7;
        pubkey[24..].fill(0);
        hll.add(&pubkey);
        assert_eq!(set(hll), [(7, 65)]);
        pubkey[31] = 1;
        pubkey[23] = 8;
        hll.add(&pubkey);
        assert_eq!(set(hll), [(7, 65), (8, 64)]);
    }

    #[test]
    fn 結合はレジスタごとに大きいほうを残す() {
        let mut hll = at_offset_8();
        let mut other = [0; HyperLogLog::REGISTERS];
        (other[1], other[2]) = (5, 3);
        hll.merge(&other);
        (other[1], other[2], other[255]) = (4, 9, 1);
        hll.merge(&other);
        assert_eq!(set(&hll), [(1, 5), (2, 9), (255, 1)]);
    }
}
