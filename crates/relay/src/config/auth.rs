use serde::Deserialize;

use super::{Config, ConfigError, invalid};

const MOST_PUBKEYS_PER_CONNECTION: usize = 256;
const MOST_CLOCK_SKEW_SECS: u64 = 24 * 60 * 60;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Auth {
    pub required_to_read: bool,
    pub required_to_write: bool,
    pub max_pubkeys_per_connection: usize,
    pub max_clock_skew_secs: u64,
}

impl Default for Auth {
    fn default() -> Self {
        Self {
            required_to_read: false,
            required_to_write: false,
            max_pubkeys_per_connection: 16,
            max_clock_skew_secs: 600,
        }
    }
}

impl Auth {
    pub fn is_required_for_everything(&self) -> bool {
        self.required_to_read && self.required_to_write
    }
}

impl Config {
    pub(super) fn validate_auth(&self) -> Result<(), ConfigError> {
        let auth = &self.auth;
        for (name, is_required) in [
            ("auth.required_to_read", auth.required_to_read),
            ("auth.required_to_write", auth.required_to_write),
        ] {
            if is_required && !self.nips.nip42 {
                return invalid(format!(
                    "{name} is true but nips.nip42 is false, so clients cannot authenticate; set nips.nip42 to true, or set {name} to false"
                ));
            }
        }
        if !(1..=MOST_PUBKEYS_PER_CONNECTION).contains(&auth.max_pubkeys_per_connection) {
            return invalid(format!(
                "auth.max_pubkeys_per_connection must be between 1 and {MOST_PUBKEYS_PER_CONNECTION}"
            ));
        }
        if !(1..=MOST_CLOCK_SKEW_SECS).contains(&auth.max_clock_skew_secs) {
            return invalid(format!(
                "auth.max_clock_skew_secs must be between 1 and {MOST_CLOCK_SKEW_SECS}"
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::config::Config;
    use crate::config::tests::{assert_invalid, assert_valid};

    const ENABLED: &str = "[nips]\nnip42 = true\n[server]\npublic_url = \"wss://relay.example/\"\n";

    #[test]
    fn 認証を求める設定は_nip_42_が有効なときだけ使える() {
        for name in ["required_to_read", "required_to_write"] {
            let required = format!("[auth]\n{name} = true\n");
            assert_valid(&[&format!("{ENABLED}{required}")]);
            assert_eq!(
                Config::from_toml(&required).unwrap_err().to_string(),
                format!(
                    "invalid configuration value: auth.{name} is true but nips.nip42 is false, \
                     so clients cannot authenticate; set nips.nip42 to true, or set auth.{name} to false"
                )
            );
        }
    }

    #[test]
    fn nip_42_には公開_url_が要る() {
        assert_invalid(&["[nips]\nnip42 = true\n"]);
        assert_valid(&[ENABLED]);
    }

    #[test]
    fn 公開鍵の数と時刻のずれの範囲を確認する() {
        assert_invalid(&[
            "[auth]\nmax_pubkeys_per_connection = 0\n",
            "[auth]\nmax_pubkeys_per_connection = 257\n",
            "[auth]\nmax_clock_skew_secs = 0\n",
            "[auth]\nmax_clock_skew_secs = 86401\n",
        ]);
        assert_valid(&[
            "[auth]\nmax_pubkeys_per_connection = 1\nmax_clock_skew_secs = 1\n",
            "[auth]\nmax_pubkeys_per_connection = 256\nmax_clock_skew_secs = 86400\n",
        ]);
    }
}
