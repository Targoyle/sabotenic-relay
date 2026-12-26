use sabotenic_proto::Pubkey;
use secp256k1::XOnlyPublicKey;

const PUBKEY_BYTES: usize = 32;
pub const MAX_PUBKEYS: usize = 100;
pub const MAX_NOTICE_BYTES: usize = MAX_PUBKEYS * PUBKEY_BYTES;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum MalformedNotice {
    #[error("the notice is empty")]
    Empty,
    #[error("the notice is larger than {MAX_NOTICE_BYTES} bytes")]
    TooLarge,
    #[error("the size of the notice is not a multiple of {PUBKEY_BYTES}")]
    PartialPubkey,
}

pub fn pubkeys_in(notice: &[u8]) -> Result<impl Iterator<Item = Pubkey>, MalformedNotice> {
    if notice.is_empty() {
        return Err(MalformedNotice::Empty);
    }
    if notice.len() > MAX_NOTICE_BYTES {
        return Err(MalformedNotice::TooLarge);
    }
    let (pubkeys, rest) = notice.as_chunks::<PUBKEY_BYTES>();
    if !rest.is_empty() {
        return Err(MalformedNotice::PartialPubkey);
    }
    Ok(pubkeys.iter().copied().filter(is_on_the_curve))
}

fn is_on_the_curve(pubkey: &Pubkey) -> bool {
    XOnlyPublicKey::from_byte_array(*pubkey).is_ok()
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use sabotenic_proto::signing::SigningKey;

    use super::*;

    fn read(notice: &[u8]) -> Result<Vec<Pubkey>, MalformedNotice> {
        pubkeys_in(notice).map(Iterator::collect)
    }

    #[test]
    fn 並んだ公開鍵を順に取り出す() {
        let keys: Vec<Pubkey> = (0..100)
            .map(|seed| SigningKey::from_seed(seed).pubkey())
            .collect();
        for count in [1, 2, 100] {
            assert_eq!(read(&keys[..count].concat()), Ok(keys[..count].to_vec()));
        }
    }

    #[test]
    fn 長さの不正な通知は全体を捨てる() {
        let key = SigningKey::from_seed(1).pubkey();
        assert_eq!(read(&[]), Err(MalformedNotice::Empty));
        for length in [1, 31, 33, 3199] {
            let notice: Vec<u8> = key.into_iter().cycle().take(length).collect();
            assert_eq!(read(&notice), Err(MalformedNotice::PartialPubkey));
        }
        for length in [3201, 3232] {
            assert_eq!(read(&vec![1; length]), Err(MalformedNotice::TooLarge));
        }
    }

    #[test]
    fn 公開鍵として無効な値だけを捨てる() {
        let (first, last) = (SigningKey::from_seed(1), SigningKey::from_seed(2));
        let notice = [first.pubkey(), [0; 32], [0xff; 32], last.pubkey()].concat();
        assert_eq!(read(&notice), Ok(vec![first.pubkey(), last.pubkey()]));
        assert_eq!(read(&[0; 32]), Ok(vec![]));
    }

    proptest! {
        #[test]
        fn どのようなバイト列でも_panic_しない(notice in prop::collection::vec(any::<u8>(), 0..4000)) {
            if let Ok(pubkeys) = read(&notice) {
                prop_assert!(pubkeys.len() <= notice.len() / 32);
            }
        }
    }
}
