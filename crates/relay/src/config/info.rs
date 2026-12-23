use serde::Deserialize;

use super::{Config, ConfigError, invalid};

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Info {
    pub name: String,
    pub description: String,
    pub pubkey: String,
    pub contact: String,
    pub software: String,
    pub icon: String,
    pub banner: String,
    pub terms_of_service: String,
    pub restricted_writes: bool,
}

impl Default for Info {
    fn default() -> Self {
        Self {
            name: "sabotenic-relay".to_owned(),
            description: String::new(),
            pubkey: String::new(),
            contact: String::new(),
            software: String::new(),
            icon: String::new(),
            banner: String::new(),
            terms_of_service: String::new(),
            restricted_writes: false,
        }
    }
}

impl Config {
    pub(super) fn validate_info(&self) -> Result<(), ConfigError> {
        let pubkey = &self.info.pubkey;
        let is_hex64 = pubkey.len() == 64
            && pubkey
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        if !pubkey.is_empty() && !is_hex64 {
            return invalid("info.pubkey must be empty or 64 lowercase hexadecimal digits");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::config::tests::assert_invalid;

    #[test]
    fn 公開鍵は小文字の_16_進数_64_文字のみ受理する() {
        assert_invalid(&["[info]\npubkey = \"ABC\"\n"]);
    }
}
