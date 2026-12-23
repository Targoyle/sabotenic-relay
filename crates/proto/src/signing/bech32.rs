use super::erase;

const LETTERS: [u8; 32] = *b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";
const GENERATOR: [u32; 5] = [
    0x3b6a_57b2,
    0x2650_8e6d,
    0x1ea1_19fa,
    0x3d42_33dd,
    0x2a14_62b3,
];
const KEY_LETTERS: usize = 52;
const CHECKSUM_LETTERS: usize = 6;
const DATA_LETTERS: usize = KEY_LETTERS + CHECKSUM_LETTERS;

pub(super) fn decode_key(prefix: &[u8], text: &[u8]) -> Option<[u8; 32]> {
    let data = text.strip_prefix(prefix)?.strip_prefix(b"1")?;
    let data: &[u8; DATA_LETTERS] = data.try_into().ok()?;
    let mut values = [0; DATA_LETTERS];
    let key = read_values(data, &mut values)
        .filter(|()| is_checksum_right(prefix, &values))
        .and_then(|()| join_bits(&values[..KEY_LETTERS]));
    erase(&mut values);
    key
}

fn read_values(data: &[u8], values: &mut [u8]) -> Option<()> {
    for (value, letter) in values.iter_mut().zip(data) {
        let position = LETTERS.iter().position(|known| known == letter)?;
        *value = u8::try_from(position).ok()?;
    }
    Some(())
}

fn is_checksum_right(prefix: &[u8], values: &[u8]) -> bool {
    let high = prefix.iter().map(|letter| letter >> 5);
    let low = prefix.iter().map(|letter| letter & 31);
    let all = high.chain([0]).chain(low).chain(values.iter().copied());
    all.fold(1, add_to_checksum) == 1
}

fn add_to_checksum(checksum: u32, value: u8) -> u32 {
    let top = checksum >> 25;
    let shifted = (checksum & 0x01ff_ffff) << 5 ^ u32::from(value);
    GENERATOR
        .iter()
        .enumerate()
        .filter(|(bit, _)| top >> bit & 1 == 1)
        .fold(shifted, |checksum, (_, term)| checksum ^ term)
}

fn join_bits(values: &[u8]) -> Option<[u8; 32]> {
    let mut key = [0; 32];
    let mut bytes = key.iter_mut();
    let mut held: u16 = 0;
    let mut held_bits = 0;
    for value in values {
        held = held << 5 | u16::from(*value);
        held_bits += 5;
        if held_bits >= 8 {
            held_bits -= 8;
            let [_, byte] = (held >> held_bits).to_be_bytes();
            *bytes.next()? = byte;
            held &= (1 << held_bits) - 1;
        }
    }
    let is_whole = bytes.next().is_none() && held == 0;
    is_whole.then_some(key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hex;

    const EXAMPLE_IN_NIP_19: &str =
        "npub10elfcs4fr0l0r8af98jlmgdh9c8tcxjvz9qkw038js35mp4dma8qzvjptg";

    #[test]
    fn nip_19_の例を読む() {
        let key = decode_key(b"npub", EXAMPLE_IN_NIP_19.as_bytes()).unwrap();
        assert_eq!(
            hex::encode(&key),
            "7e7e9c42a91bfef19fa929e5fda1b72e0ebc1a4c1141673e2794234d86addf4e"
        );
    }

    #[test]
    fn 接頭辞と長さが違うものは読まない() {
        let decode = |text: &str| decode_key(b"npub", text.as_bytes());
        assert_eq!(decode_key(b"nsec", EXAMPLE_IN_NIP_19.as_bytes()), None);
        assert_eq!(decode(&EXAMPLE_IN_NIP_19.replace('1', "")), None);
        for len in 0..EXAMPLE_IN_NIP_19.len() {
            assert_eq!(decode(&EXAMPLE_IN_NIP_19[..len]), None, "{len}");
        }
        assert_eq!(decode(&format!("{EXAMPLE_IN_NIP_19}q")), None);
        assert_eq!(decode(&EXAMPLE_IN_NIP_19.to_uppercase()), None);
    }

    #[test]
    fn どの_1_文字を変えても読まない() {
        let data_starts_at = "npub1".len();
        for at in data_starts_at..EXAMPLE_IN_NIP_19.len() {
            for letter in LETTERS.iter().chain(b"1bioB\0\xff") {
                let mut text = EXAMPLE_IN_NIP_19.as_bytes().to_vec();
                if text[at] == *letter {
                    continue;
                }
                text[at] = *letter;
                assert_eq!(decode_key(b"npub", &text), None, "{at} {letter}");
            }
        }
    }

    #[test]
    fn 鍵の長さに合わせた余りのビットが_0_でなければ読まない() {
        let mut values = [0; KEY_LETTERS];
        assert_eq!(join_bits(&values), Some([0; 32]));
        values[KEY_LETTERS - 1] = 0b10000;
        let mut last_bit_set = [0; 32];
        last_bit_set[31] = 1;
        assert_eq!(join_bits(&values), Some(last_bit_set));
        for padding in 1..16 {
            values[KEY_LETTERS - 1] = padding;
            assert_eq!(join_bits(&values), None, "{padding}");
        }
        assert_eq!(join_bits(&[0; KEY_LETTERS - 1]), None);
        assert_eq!(join_bits(&[0; KEY_LETTERS + 2]), None);
    }
}
