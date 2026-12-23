mod access;
mod access_log;
mod auth;
mod info;
mod limits;
mod link;
mod log;
mod management;
mod metrics;
mod nips;
mod public_url;
mod search;
mod server;
mod storage;
mod sync;
mod web;

use std::fmt::{self, Display, Formatter};
use std::path::{Path, PathBuf};

use serde::Deserialize;

pub use self::access::{Access, COUNTRY_NOT_KNOWN, UnknownCountry};
pub use self::access_log::AccessLog;
pub use self::auth::Auth;
pub use self::info::Info;
pub use self::limits::Limits;
pub use self::log::{Log, LogLevel};
pub use self::management::Management;
pub use self::metrics::Metrics;
pub use self::nips::Nips;
pub use self::public_url::PublicUrl;
pub use self::search::Search;
pub use self::server::{ListenAddress, Server, SocketMode};
pub use self::storage::{Durability, Storage};
pub use self::sync::Sync;
pub use self::web::Web;
use crate::icon::{Icon, IconError};
use crate::moderation::{Moderation, StateFileError};

const MIB: usize = 1024 * 1024;
const MAX_INTERVAL_SECS: u64 = 366 * 24 * 60 * 60;
const REMOVED_KEYS: [RemovedKey; 1] = [RemovedKey {
    section: "search",
    key: "enabled",
    replacement: "nips.nip50",
}];

struct RemovedKey {
    section: &'static str,
    key: &'static str,
    replacement: &'static str,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub nips: Nips,
    pub server: Server,
    pub access: Access,
    pub auth: Auth,
    pub storage: Storage,
    pub limits: Limits,
    pub search: Search,
    pub sync: Sync,
    pub info: Info,
    pub management: Management,
    pub web: Web,
    pub log: Log,
    pub access_log: AccessLog,
    pub metrics: Metrics,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read the configuration file ({path}): {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("invalid configuration format: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("invalid configuration value: {0}")]
    Invalid(String),
    #[error(transparent)]
    Icon(#[from] IconError),
    #[error(transparent)]
    ManagementState(#[from] StateFileError),
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_owned(),
            source,
        })?;
        Self::from_toml(&text)
    }

    pub fn from_toml(text: &str) -> Result<Self, ConfigError> {
        let config: Self = toml::from_str(text).map_err(|error| match removed_key_in(text) {
            Some(removed) => ConfigError::Invalid(removed.to_string()),
            None => ConfigError::Parse(error),
        })?;
        config.validate()?;
        Ok(config)
    }

    pub fn check_files(&self) -> Result<(), ConfigError> {
        Icon::load(&self.web)?;
        Moderation::check_file(self)?;
        Ok(())
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        self.validate_server()?;
        self.validate_access()?;
        self.validate_storage()?;
        self.validate_limits()?;
        self.validate_nips()?;
        self.validate_auth()?;
        self.validate_search()?;
        self.validate_sync()?;
        self.validate_info()?;
        self.validate_management()?;
        self.validate_access_log()?;
        self.validate_metrics()
    }

    pub fn warnings(&self) -> Vec<&'static str> {
        [
            self.server_warnings(),
            self.access_warnings(),
            self.limits_warnings(),
            self.info_warnings(),
            self.access_log_warnings(),
            self.metrics_warnings(),
        ]
        .concat()
    }
}

impl Display for RemovedKey {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let Self {
            section,
            key,
            replacement,
        } = self;
        write!(f, "{section}.{key} was removed; use {replacement} instead")
    }
}

fn removed_key_in(text: &str) -> Option<RemovedKey> {
    let table: toml::Table = text.parse().ok()?;
    REMOVED_KEYS.into_iter().find(|removed| {
        table
            .get(removed.section)
            .is_some_and(|section| section.get(removed.key).is_some())
    })
}

fn invalid(message: impl Into<String>) -> Result<(), ConfigError> {
    Err(ConfigError::Invalid(message.into()))
}

fn check_interval(name: &str, secs: u64) -> Result<(), ConfigError> {
    if secs > MAX_INTERVAL_SECS {
        return invalid(format!("{name} must be at most {MAX_INTERVAL_SECS}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    const EXAMPLE: &str = include_str!("../../../config/relay.example.toml");

    #[test]
    fn 設定サンプルファイルは既定値と一致する() {
        let example = Config::from_toml(EXAMPLE).expect("設定サンプルファイルを読める");
        assert_eq!(example, Config::default());
    }

    pub fn keys_accepted_in(table: &str) -> BTreeSet<String> {
        match Config::from_toml(&format!("{table}\nunknown = 0\n")) {
            Err(ConfigError::Parse(error)) => {
                let quoted = error.message().split('`').skip(1).step_by(2);
                quoted.skip(1).map(str::to_owned).collect()
            }
            other => panic!("未知の項目としてエラーになるはず: {other:?}"),
        }
    }

    #[test]
    fn 設定サンプルファイルは全項目を網羅している() {
        let example: toml::Table = EXAMPLE.parse().expect("設定サンプルファイルを読める");
        let keys = |table: &toml::Table| table.keys().cloned().collect::<BTreeSet<_>>();
        assert_eq!(keys(&example), keys_accepted_in(""));
        for (name, value) in &example {
            let section = value.as_table().expect("節はテーブルである");
            assert_eq!(keys(section), keys_accepted_in(&format!("[{name}]")));
        }
    }

    #[test]
    fn 空の設定は既定値になる() {
        assert_eq!(
            Config::from_toml("").expect("空でも読める"),
            Config::default()
        );
    }

    #[test]
    fn 既定値は検証を通過する() {
        Config::default().validate().expect("既定値は正しい");
    }

    #[test]
    fn 未知の項目はエラーになる() {
        assert!(matches!(
            Config::from_toml("[server]\nlistn = \"127.0.0.1:1\"\n"),
            Err(ConfigError::Parse(_))
        ));
        assert!(matches!(
            Config::from_toml("[sever]\n"),
            Err(ConfigError::Parse(_))
        ));
    }

    #[test]
    fn 廃止した項目が残っていれば_代わりの項目を案内する() {
        for text in [
            "[search]\nenabled = true\n",
            "[search]\nenabled = false\nmemory_mib = 1\n",
            "search.enabled = true\n",
            "[nips]\nnip50 = true\n[search]\nenabled = true\n",
        ] {
            let error = Config::from_toml(text).unwrap_err();
            assert_eq!(
                error.to_string(),
                "invalid configuration value: search.enabled was removed; use nips.nip50 instead",
                "{text:?}"
            );
        }
    }

    pub fn assert_invalid(texts: &[&str]) {
        for text in texts {
            assert!(
                matches!(Config::from_toml(text), Err(ConfigError::Invalid(_))),
                "エラーになるはず: {text:?}"
            );
        }
    }

    pub fn assert_valid(texts: &[&str]) {
        for text in texts {
            Config::from_toml(text).unwrap_or_else(|e| panic!("読めるはず: {text:?}: {e}"));
        }
    }
}
