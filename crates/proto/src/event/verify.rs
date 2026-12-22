use secp256k1::XOnlyPublicKey;
use secp256k1::schnorr::{self, Signature};
use sha2::{Digest, Sha256};

use super::{Event, Id, Pubkey, Sig};

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum VerifyError {
    #[error("event id does not match its content")]
    IdMismatch,
    #[error("event has a public key that is not on the curve")]
    InvalidPubkey,
    #[error("event signature is invalid")]
    InvalidSignature,
}

impl Event {
    pub fn compute_id(&self, scratch: &mut Vec<u8>) -> Id {
        scratch.clear();
        self.write_id_preimage(scratch);
        Sha256::digest(&scratch).into()
    }

    pub fn verify_id(&self, scratch: &mut Vec<u8>) -> Result<(), VerifyError> {
        if self.compute_id(scratch) == self.id {
            Ok(())
        } else {
            Err(VerifyError::IdMismatch)
        }
    }

    pub fn verify_signature(&self) -> Result<(), VerifyError> {
        verify_schnorr(&self.id, &self.pubkey, &self.sig)
    }

    pub fn verify(&self, scratch: &mut Vec<u8>) -> Result<(), VerifyError> {
        self.verify_id(scratch)?;
        self.verify_signature()
    }

    pub fn verify_and_write_json(&self, out: &mut Vec<u8>) -> Result<(), VerifyError> {
        let start = out.len();
        let result = if self.write_json_and_compute_id(out) == self.id {
            self.verify_signature()
        } else {
            Err(VerifyError::IdMismatch)
        };
        if result.is_err() {
            out.truncate(start);
        }
        result
    }
}

pub fn verify_schnorr(message: &[u8], pubkey: &Pubkey, sig: &Sig) -> Result<(), VerifyError> {
    let pubkey =
        XOnlyPublicKey::from_byte_array(*pubkey).map_err(|_| VerifyError::InvalidPubkey)?;
    schnorr::verify(&Signature::from_byte_array(*sig), message, &pubkey)
        .map_err(|_| VerifyError::InvalidSignature)
}
