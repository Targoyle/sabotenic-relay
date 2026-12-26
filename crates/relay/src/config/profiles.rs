use serde::Deserialize;

use super::metrics::optional_listen_address;
use super::server::check_socket_path;
use super::{Config, ConfigError, ListenAddress, invalid};

const MOST_AUTHORS: usize = 100;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Profiles {
    #[serde(deserialize_with = "optional_listen_address")]
    pub wanted_socket: Option<ListenAddress>,
    pub max_authors: usize,
}

impl Default for Profiles {
    fn default() -> Self {
        Self {
            wanted_socket: None,
            max_authors: 8,
        }
    }
}

impl Config {
    pub(super) fn validate_profiles(&self) -> Result<(), ConfigError> {
        let profiles = &self.profiles;
        if !(1..=MOST_AUTHORS).contains(&profiles.max_authors) {
            return invalid(format!(
                "profiles.max_authors must be between 1 and {MOST_AUTHORS}"
            ));
        }
        let Some(address) = &profiles.wanted_socket else {
            return Ok(());
        };
        if matches!(address, ListenAddress::Tcp(_)) {
            return invalid("profiles.wanted_socket must be a Unix domain socket (unix:<path>)");
        }
        check_socket_path("profiles.wanted_socket", address)?;
        if [Some(&self.server.listen), self.metrics.listen.as_ref()].contains(&Some(address)) {
            return invalid(
                "profiles.wanted_socket must differ from server.listen and metrics.listen",
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::tests::assert_invalid;

    #[test]
    fn 公開鍵の数の範囲と_通知先の形式を確認する() {
        assert_invalid(&[
            "[profiles]\nmax_authors = 0\n",
            "[profiles]\nmax_authors = 101\n",
            "[profiles]\nwanted_socket = \"127.0.0.1:7778\"\n",
        ]);
        let read = |text: &str| Config::from_toml(text).unwrap().profiles;
        assert_eq!(read("").wanted_socket, None);
        assert_eq!(read("[profiles]\nwanted_socket = \"\"\n"), read(""));
        for allowed in [1, 100] {
            let text = format!("[profiles]\nmax_authors = {allowed}\n");
            assert_eq!(read(&text).max_authors, allowed);
        }
    }

    #[cfg(unix)]
    #[test]
    fn 通知先は_unix_ドメインソケットで_ほかの待ち受けと重ならない() {
        let config = Config::from_toml("[profiles]\nwanted_socket = \"unix:/run/a.sock\"\n");
        assert_eq!(
            config.unwrap().profiles.wanted_socket,
            Some(ListenAddress::Unix("/run/a.sock".into()))
        );
        let too_long = format!(
            "[profiles]\nwanted_socket = \"unix:/{}\"\n",
            "a".repeat(200)
        );
        assert_invalid(&[
            "[server]\nlisten = \"unix:/run/a.sock\"\n[profiles]\nwanted_socket = \"unix:/run/a.sock\"\n",
            "[metrics]\nlisten = \"unix:/run/a.sock\"\n[profiles]\nwanted_socket = \"unix:/run/a.sock\"\n",
            &too_long,
        ]);
    }
}
