use secp256k1::XOnlyPublicKey;
use secp256k1::schnorr::{self, Signature};
use sha2::{Digest, Sha256};

use super::{Event, Id, Pubkey, Sig};
use crate::json::{Controls, FormDependence};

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
    #[must_use]
    pub fn compute_id(&self, scratch: &mut Vec<u8>) -> Id {
        self.hash_preimage(Controls::Verbatim, scratch).0
    }

    pub fn verify_id(&self, scratch: &mut Vec<u8>) -> Result<(), VerifyError> {
        let (id, dependence) = self.hash_preimage(Controls::Verbatim, scratch);
        if id == self.id
            || dependence == FormDependence::DiffersByForm
                && self.hash_preimage(Controls::Escaped, scratch).0 == self.id
        {
            Ok(())
        } else {
            Err(VerifyError::IdMismatch)
        }
    }

    pub fn verify_id_and_write_json(&self, out: &mut Vec<u8>) -> Result<(), VerifyError> {
        let start = out.len();
        let (id, dependence) = self.write_json_and_hash_escaped_form(out);
        if id == self.id
            || dependence == FormDependence::DiffersByForm
                && self.compute_id(&mut Vec::new()) == self.id
        {
            Ok(())
        } else {
            out.truncate(start);
            Err(VerifyError::IdMismatch)
        }
    }

    pub fn verify_signature_of_claimed_id(&self) -> Result<(), VerifyError> {
        verify_schnorr(&self.id, &self.pubkey, &self.sig)
    }

    pub fn verify(&self, scratch: &mut Vec<u8>) -> Result<(), VerifyError> {
        self.verify_id(scratch)?;
        self.verify_signature_of_claimed_id()
    }

    pub fn verify_and_write_json(&self, out: &mut Vec<u8>) -> Result<(), VerifyError> {
        let start = out.len();
        self.verify_id_and_write_json(out)?;
        self.verify_signature_of_claimed_id()
            .inspect_err(|_| out.truncate(start))
    }

    fn hash_preimage(&self, controls: Controls, scratch: &mut Vec<u8>) -> (Id, FormDependence) {
        scratch.clear();
        let dependence = self.write_preimage(controls, scratch);
        (Sha256::digest(&scratch).into(), dependence)
    }
}

pub fn verify_schnorr(message: &[u8], pubkey: &Pubkey, sig: &Sig) -> Result<(), VerifyError> {
    let pubkey =
        XOnlyPublicKey::from_byte_array(*pubkey).map_err(|_| VerifyError::InvalidPubkey)?;
    schnorr::verify(&Signature::from_byte_array(*sig), message, &pubkey)
        .map_err(|_| VerifyError::InvalidSignature)
}
