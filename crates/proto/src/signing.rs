mod bech32;

use std::fmt;
use std::hint::black_box;

use secp256k1::{Keypair, schnorr};
use sha2::{Digest, Sha256};

use crate::event::{Event, Id, Pubkey, Sig};
use crate::hex;

const SECRET_KEY_PREFIX: &[u8] = b"nsec";

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InvalidSecretKey {
    #[error("secret key is out of range")]
    OutOfRange,
    #[error("secret key must be 64 lowercase hexadecimal digits or start with nsec1")]
    Format,
}

#[derive(Clone)]
pub struct SigningKey(Keypair);

impl SigningKey {
    pub fn from_bytes(secret: [u8; 32]) -> Result<Self, InvalidSecretKey> {
        Keypair::from_secret_bytes(secret)
            .map(Self)
            .map_err(|_| InvalidSecretKey::OutOfRange)
    }

    pub fn from_text(text: &[u8]) -> Result<Self, InvalidSecretKey> {
        let mut secret = hex::decode(text)
            .or_else(|| bech32::decode_key(SECRET_KEY_PREFIX, text))
            .ok_or(InvalidSecretKey::Format)?;
        let key = Self::from_bytes(secret);
        erase(&mut secret);
        key
    }

    pub fn from_seed(seed: u64) -> Self {
        let mut secret: [u8; 32] = Sha256::new()
            .chain_update(b"sabotenic-proto test key")
            .chain_update(seed.to_be_bytes())
            .finalize()
            .into();
        loop {
            if let Ok(key) = Self::from_bytes(secret) {
                return key;
            }
            secret = Sha256::digest(secret).into();
        }
    }

    pub fn pubkey(&self) -> Pubkey {
        self.0.x_only_public_key().0.to_byte_array()
    }

    pub fn sign_id(&self, id: &Id) -> Sig {
        schnorr::sign_no_aux_rand(id, &self.0).to_byte_array()
    }

    pub fn sign_event(
        &self,
        created_at: u64,
        kind: u16,
        tags: Vec<Vec<String>>,
        content: impl Into<String>,
    ) -> Event {
        let mut event = self.unsigned_event(created_at, kind, tags, content.into());
        event.sig = self.sign_id(&event.id);
        event
    }

    pub fn sign_event_with_randomness(
        &self,
        created_at: u64,
        kind: u16,
        tags: Vec<Vec<String>>,
        content: impl Into<String>,
        randomness: &[u8; 32],
    ) -> Event {
        let mut event = self.unsigned_event(created_at, kind, tags, content.into());
        event.sig = schnorr::sign_with_aux_rand(&event.id, &self.0, randomness).to_byte_array();
        event
    }

    fn unsigned_event(
        &self,
        created_at: u64,
        kind: u16,
        tags: Vec<Vec<String>>,
        content: String,
    ) -> Event {
        let mut event = Event {
            id: [0; 32],
            pubkey: self.pubkey(),
            created_at,
            kind,
            tags,
            content,
            sig: [0; 64],
        };
        event.id = event.compute_id(&mut Vec::new());
        event
    }
}

impl fmt::Debug for SigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SigningKey({})", hex::encode(&self.pubkey()))
    }
}

impl Drop for SigningKey {
    fn drop(&mut self) {
        self.0.non_secure_erase();
    }
}

pub fn erase(secret: &mut [u8]) {
    secret.fill(0);
    black_box(secret);
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE_IN_NIP_19: &str =
        "nsec1vl029mgpspedva04g90vltkh6fvh240zqtv9k0t9af8935ke9laqsnlfe5";
    const HEX_IN_NIP_19: &str = "67dea2ed018072d675f5415ecfaed7d2597555e202d85b3d65ea4e58d2d92ffa";

    fn read(text: &str) -> Result<Pubkey, InvalidSecretKey> {
        SigningKey::from_text(text.as_bytes()).map(|key| key.pubkey())
    }

    #[test]
    fn 十六進数と_nsec_の_どちらの形式でも同じ鍵になる() {
        let secret = hex::decode(HEX_IN_NIP_19.as_bytes()).unwrap();
        let expected = SigningKey::from_bytes(secret).unwrap().pubkey();
        assert_eq!(read(HEX_IN_NIP_19), Ok(expected));
        assert_eq!(read(EXAMPLE_IN_NIP_19), Ok(expected));
    }

    #[test]
    fn 形式の誤りと範囲外の値を区別して拒否する() {
        for text in [
            "",
            " ",
            &HEX_IN_NIP_19[1..],
            &format!("{HEX_IN_NIP_19}0"),
            &format!("{HEX_IN_NIP_19}\n"),
            &HEX_IN_NIP_19.to_uppercase(),
            &EXAMPLE_IN_NIP_19.to_uppercase(),
            &EXAMPLE_IN_NIP_19.replace("nsec", "npub"),
            &EXAMPLE_IN_NIP_19.replace("nlfe5", "nlfe4"),
        ] {
            assert_eq!(read(text), Err(InvalidSecretKey::Format), "{text:?}");
        }
        for text in ["00".repeat(32), "ff".repeat(32)] {
            assert_eq!(read(&text), Err(InvalidSecretKey::OutOfRange), "{text}");
        }
    }

    #[test]
    fn エラーにもデバッグ表示にも秘密鍵を含めない() {
        let key = SigningKey::from_text(HEX_IN_NIP_19.as_bytes()).unwrap();
        assert_eq!(
            format!("{key:?}"),
            format!("SigningKey({})", hex::encode(&key.pubkey()))
        );
        let almost = &HEX_IN_NIP_19[1..];
        let error = SigningKey::from_text(almost.as_bytes()).unwrap_err();
        assert!(!format!("{error} {error:?}").contains(&almost[..8]));
    }

    #[test]
    fn 補助乱数を使った署名も検証に通り_乱数ごとに異なる() {
        let key = SigningKey::from_seed(1);
        let sign =
            |randomness| key.sign_event_with_randomness(1, 1, vec![], "x", &[randomness; 32]);
        let events = [1, 2].map(sign);
        for event in &events {
            event.verify(&mut Vec::new()).unwrap();
        }
        assert_eq!(events[0].id, events[1].id);
        assert_ne!(events[0].sig, events[1].sig);
    }

    #[test]
    fn 消去すると_すべて_0_になる() {
        let mut secret = [7; 32];
        erase(&mut secret);
        assert_eq!(secret, [0; 32]);
    }
}
