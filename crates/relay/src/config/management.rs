use std::path::PathBuf;

use sabotenic_proto::{Pubkey, hex};
use serde::{Deserialize, Deserializer};

use super::{Config, ConfigError, invalid};

const MAX_ADMINS: usize = 64;
const LEAST_BODY_BYTES: usize = 1024;
const MOST_BODY_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Management {
    #[serde(deserialize_with = "public_keys")]
    pub admins: Vec<Pubkey>,
    pub state_file: PathBuf,
    pub only_allowed_pubkeys_can_write: bool,
    pub max_body_bytes: usize,
    pub erase_banned_events: bool,
}

impl Default for Management {
    fn default() -> Self {
        Self {
            admins: Vec::new(),
            state_file: PathBuf::new(),
            only_allowed_pubkeys_can_write: false,
            max_body_bytes: 64 * 1024,
            erase_banned_events: true,
        }
    }
}

fn public_keys<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<Pubkey>, D::Error> {
    Vec::<String>::deserialize(deserializer)?
        .into_iter()
        .map(|text| {
            hex::decode(text.as_bytes()).ok_or_else(|| {
                serde::de::Error::custom(format!(
                    "public key must be 64 lowercase hexadecimal digits: {text:?}"
                ))
            })
        })
        .collect()
}

impl Config {
    pub(super) fn validate_management(&self) -> Result<(), ConfigError> {
        let management = &self.management;
        let has_state_file = !management.state_file.as_os_str().is_empty();
        if self.nips.nip86 && management.admins.is_empty() {
            return invalid(
                "nips.nip86 is true but management.admins is empty, so nobody can use the management API; set management.admins, or set nips.nip86 to false",
            );
        }
        if self.nips.nip86 && !has_state_file {
            return invalid(
                "nips.nip86 is true but management.state_file is empty; set management.state_file, or set nips.nip86 to false",
            );
        }
        if management.only_allowed_pubkeys_can_write && !has_state_file {
            return invalid(
                "management.only_allowed_pubkeys_can_write is true but management.state_file, which has the allowed public keys, is empty",
            );
        }
        if management.admins.len() > MAX_ADMINS {
            return invalid(format!(
                "management.admins must have at most {MAX_ADMINS} entries"
            ));
        }
        if !(LEAST_BODY_BYTES..=MOST_BODY_BYTES).contains(&management.max_body_bytes) {
            return invalid(format!(
                "management.max_body_bytes must be between {LEAST_BODY_BYTES} and {MOST_BODY_BYTES}"
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::tests::{assert_invalid, assert_valid};

    const URL: &str = "[server]\npublic_url = \"wss://relay.example\"\n";

    fn management(items: &str) -> String {
        format!("{URL}[nips]\nnip86 = true\n[management]\n{items}\n")
    }

    #[test]
    fn 管理_api_は_公開_url_と管理者と状態のファイルがそろわなければ有効にできない() {
        let admin = format!("admins = [\"{}\"]", "0a".repeat(32));
        let file = "state_file = \"management.json\"";
        assert_valid(&[&management(&format!("{admin}\n{file}"))]);
        let without_url = management(&format!("{admin}\n{file}")).replace(URL, "");
        for text in [
            management(&admin),
            management(file),
            management(""),
            without_url,
        ] {
            assert_invalid(&[&text]);
        }
    }

    #[test]
    fn 許可した公開鍵だけが書き込める設定には_状態のファイルが必要になる() {
        assert_invalid(&["[management]\nonly_allowed_pubkeys_can_write = true\n"]);
        assert_valid(&[
            "[management]\nonly_allowed_pubkeys_can_write = true\nstate_file = \"management.json\"\n",
        ]);
    }

    #[test]
    fn 管理者の公開鍵は小文字の_16_進数_64_文字のみ受理する() {
        for text in ["", "0a", &"0A".repeat(32), &"0a".repeat(33), "npub1xxxx"] {
            let result = Config::from_toml(&format!("[management]\nadmins = [\"{text}\"]\n"));
            assert!(matches!(result, Err(ConfigError::Parse(_))), "{text}");
        }
        let config = Config::from_toml(&format!(
            "[management]\nadmins = [\"{}\"]\n",
            "0a".repeat(32)
        ));
        assert_eq!(config.unwrap().management.admins, [[0x0a; 32]]);
    }

    #[test]
    fn 本文のサイズの上限と管理者の数の範囲を確認する() {
        let admins = |count: usize| {
            let key = format!("\"{}\"", "0a".repeat(32));
            format!("[management]\nadmins = [{}]\n", vec![key; count].join(","))
        };
        assert_invalid(&[
            "[management]\nmax_body_bytes = 1023\n",
            "[management]\nmax_body_bytes = 1048577\n",
            &admins(65),
        ]);
        assert_valid(&[
            "[management]\nmax_body_bytes = 1024\n",
            "[management]\nmax_body_bytes = 1048576\n",
            &admins(64),
        ]);
    }
}
