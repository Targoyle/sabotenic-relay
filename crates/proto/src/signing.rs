use std::fmt;

use secp256k1::{Keypair, schnorr};
use sha2::{Digest, Sha256};

use crate::event::{Event, Id, Pubkey, Sig};

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("secret key is out of range")]
pub struct InvalidSecretKey;

#[derive(Clone)]
pub struct SigningKey(Keypair);

impl SigningKey {
    pub fn from_bytes(secret: [u8; 32]) -> Result<Self, InvalidSecretKey> {
        Keypair::from_secret_bytes(secret)
            .map(Self)
            .map_err(|_| InvalidSecretKey)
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
        let mut event = Event {
            id: [0; 32],
            pubkey: self.pubkey(),
            created_at,
            kind,
            tags,
            content: content.into(),
            sig: [0; 64],
        };
        event.id = event.compute_id(&mut Vec::new());
        event.sig = self.sign_id(&event.id);
        event
    }
}

impl fmt::Debug for SigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SigningKey({})", crate::hex::encode(&self.pubkey()))
    }
}
