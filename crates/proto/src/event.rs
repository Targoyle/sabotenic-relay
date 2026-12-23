mod embedded;
mod parse;
mod verify;
mod write;

pub use embedded::embeds_protected_event;
pub use parse::{EventError, EventField, EventLimits};
pub use verify::{VerifyError, verify_schnorr};

pub(crate) use parse::salvage_id;

use crate::de::parse_decimal;

const PROTECTED_TAG: &str = "-";

pub type Id = [u8; 32];
pub type Pubkey = [u8; 32];
pub type Sig = [u8; 64];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub id: Id,
    pub pubkey: Pubkey,
    pub created_at: u64,
    pub kind: u16,
    pub tags: Vec<Vec<String>>,
    pub content: String,
    pub sig: Sig,
}

pub trait EventView {
    fn id(&self) -> &Id;
    fn pubkey(&self) -> &Pubkey;
    fn created_at(&self) -> u64;
    fn kind(&self) -> u16;
    fn indexed_tags(&self) -> impl Iterator<Item = (u8, &[u8])>;
}

impl Event {
    pub fn tag_value(&self, name: &str) -> Option<&str> {
        self.tags
            .iter()
            .find(|t| t.first().is_some_and(|n| n == name))
            .and_then(|t| t.get(1))
            .map(String::as_str)
    }

    pub fn d_tag(&self) -> &str {
        self.tag_value("d").unwrap_or("")
    }

    pub fn expiration(&self) -> Option<u64> {
        parse_decimal(self.tag_value("expiration")?)
    }

    pub fn is_protected(&self) -> bool {
        self.tags
            .iter()
            .any(|t| t.first().is_some_and(|name| name == PROTECTED_TAG))
    }
}

impl EventView for Event {
    fn id(&self) -> &Id {
        &self.id
    }

    fn pubkey(&self) -> &Pubkey {
        &self.pubkey
    }

    fn created_at(&self) -> u64 {
        self.created_at
    }

    fn kind(&self) -> u16 {
        self.kind
    }

    fn indexed_tags(&self) -> impl Iterator<Item = (u8, &[u8])> {
        self.tags.iter().filter_map(|t| {
            let name = t.first()?.as_bytes();
            let value = t.get(1)?;
            (name.len() == 1 && name[0].is_ascii_alphabetic()).then(|| (name[0], value.as_bytes()))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(tags: &[&[&str]]) -> Event {
        Event {
            id: [1; 32],
            pubkey: [2; 32],
            created_at: 1_700_000_000,
            kind: 1,
            tags: tags
                .iter()
                .map(|t| t.iter().map(|s| s.to_string()).collect())
                .collect(),
            content: String::new(),
            sig: [3; 64],
        }
    }

    #[test]
    fn indexed_tags_は英字1文字で値を持つタグのみを返す() {
        let ev = event(&[
            &["e", "aa", "wss://example.invalid"],
            &["p"],
            &["title", "x"],
            &["P", "bb"],
            &["1", "cc"],
            &[],
            &["t", ""],
        ]);
        let got: Vec<(u8, Vec<u8>)> = ev.indexed_tags().map(|(n, v)| (n, v.to_vec())).collect();
        assert_eq!(
            got,
            vec![
                (b'e', b"aa".to_vec()),
                (b'P', b"bb".to_vec()),
                (b't', b"".to_vec())
            ]
        );
    }

    #[test]
    fn d_tag_は無ければ空文字列() {
        assert_eq!(event(&[]).d_tag(), "");
        assert_eq!(event(&[&["d"]]).d_tag(), "");
        assert_eq!(event(&[&["d", "x"], &["d", "y"]]).d_tag(), "x");
    }

    #[test]
    fn expiration_は数値のみを解釈する() {
        assert_eq!(
            event(&[&["expiration", "1700000100"]]).expiration(),
            Some(1_700_000_100)
        );
        for text in [
            "",
            "soon",
            "+1700000100",
            "-1",
            "1.5",
            "1e9",
            " 1",
            "18446744073709551616",
        ] {
            assert_eq!(event(&[&["expiration", text]]).expiration(), None, "{text}");
        }
        assert_eq!(event(&[&["expiration"]]).expiration(), None);
        assert_eq!(event(&[]).expiration(), None);
    }

    #[test]
    fn is_protected_は先頭要素が保護タグのタグを要素数によらず検出する() {
        for tags in [
            &[&["-"][..]][..],
            &[&["-", ""]],
            &[&["-", "x", "y"]],
            &[&["t", "a"], &[], &["-"]],
        ] {
            assert!(event(tags).is_protected(), "{tags:?}");
        }
        for tags in [
            &[][..],
            &[&[][..]],
            &[&[""]],
            &[&["--"]],
            &[&[" -"]],
            &[&["t", "-"]],
            &[&["", "-"]],
        ] {
            assert!(!event(tags).is_protected(), "{tags:?}");
        }
    }
}
