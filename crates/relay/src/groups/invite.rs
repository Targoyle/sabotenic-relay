use std::fmt::{self, Debug, Formatter};
use std::hint::black_box;

use sabotenic_proto::{Event, Pubkey};
use sha2::{Digest, Sha256};

#[derive(Clone, PartialEq, Eq)]
pub struct InviteCode([u8; 32]);

impl InviteCode {
    pub fn new(text: &str) -> Self {
        Self(Sha256::digest(text).into())
    }

    pub fn from_bytes(digest: [u8; 32]) -> Self {
        Self(digest)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    fn matches(&self, other: &Self) -> bool {
        let difference = self
            .0
            .iter()
            .zip(&other.0)
            .fold(0, |difference, (a, b)| difference | (a ^ b));
        black_box(difference) == 0
    }

    pub fn is_among<'a>(&self, codes: impl IntoIterator<Item = &'a Self>) -> bool {
        codes
            .into_iter()
            .fold(false, |found, code| found | self.matches(code))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invite {
    pub code: InviteCode,
    pub author: Pubkey,
    pub created_at: u64,
}

impl Invite {
    pub fn new(code: &str, event: &Event) -> Self {
        Self {
            code: InviteCode::new(code),
            author: event.pubkey,
            created_at: event.created_at,
        }
    }
}

impl Debug for InviteCode {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("InviteCode(hidden)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 同じコードだけが一致し_デバッグ出力にコードを含めない() {
        let codes = ["pizza", "pizz", "", "ピザ"].map(InviteCode::new);
        for (at, code) in codes.iter().enumerate() {
            let others = codes.iter().enumerate().filter(|(other, _)| *other != at);
            assert!(code.is_among(&codes));
            assert!(!code.is_among(others.map(|(_, code)| code)));
        }
        assert!(!codes[0].is_among([]));
        assert_eq!(format!("{:?}", codes[0]), "InviteCode(hidden)");
    }
}
