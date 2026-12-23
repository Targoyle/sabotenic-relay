use std::path::PathBuf;

use serde::Deserialize;

use super::{Config, ConfigError, invalid};

const MAX_KEEP_DAYS: u32 = 36_500;
const MAX_ACCESS_LOG_FILE_MIB: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AccessLog {
    pub enabled: bool,
    pub dir: PathBuf,
    pub keep_days: u32,
    pub max_file_size_mib: u64,
    pub queries: bool,
    pub line_rate_per_sec_per_ip: u32,
    pub line_burst_per_ip: u32,
}

impl Default for AccessLog {
    fn default() -> Self {
        Self {
            enabled: false,
            dir: PathBuf::new(),
            keep_days: 0,
            max_file_size_mib: 1024,
            queries: false,
            line_rate_per_sec_per_ip: 10,
            line_burst_per_ip: 200,
        }
    }
}

impl Config {
    pub(super) fn validate_access_log(&self) -> Result<(), ConfigError> {
        let access_log = &self.access_log;
        if access_log.enabled && access_log.dir.as_os_str().is_empty() {
            return invalid("access_log.dir must not be empty when access_log.enabled is true");
        }
        if access_log.keep_days > MAX_KEEP_DAYS {
            return invalid(format!(
                "access_log.keep_days must be at most {MAX_KEEP_DAYS}"
            ));
        }
        if access_log.max_file_size_mib > MAX_ACCESS_LOG_FILE_MIB {
            return invalid(format!(
                "access_log.max_file_size_mib must be at most {MAX_ACCESS_LOG_FILE_MIB}"
            ));
        }
        if (access_log.line_rate_per_sec_per_ip == 0) != (access_log.line_burst_per_ip == 0) {
            return invalid(
                "access_log.line_rate_per_sec_per_ip and access_log.line_burst_per_ip must both be 0 or both be at least 1",
            );
        }
        Ok(())
    }

    pub(super) fn access_log_warnings(&self) -> Vec<&'static str> {
        (self.access_log.enabled && self.cannot_tell_clients_apart())
            .then_some(
                "listening on loopback or a Unix domain socket while server.client_ip_header is empty; behind a proxy or tunnel on the same machine, the access log has the address of the proxy instead of the addresses of the clients, and all clients share one limit on its lines",
            )
            .into_iter()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use crate::config::Config;
    use crate::config::tests::{assert_invalid, assert_valid};

    #[test]
    fn アクセスログの設定の組み合わせを確認する() {
        assert_invalid(&[
            "[access_log]\nenabled = true\n",
            "[access_log]\nenabled = true\ndir = \"\"\nkeep_days = 7\n",
            "[access_log]\nkeep_days = 36501\n",
            "[access_log]\nmax_file_size_mib = 16777217\n",
            "[access_log]\nline_rate_per_sec_per_ip = 0\n",
            "[access_log]\nline_burst_per_ip = 0\n",
        ]);
        assert_valid(&[
            "[access_log]\nenabled = true\ndir = \"log\"\n",
            "[access_log]\nkeep_days = 36500\nqueries = true\n",
            "[access_log]\nmax_file_size_mib = 0\n",
            "[access_log]\nmax_file_size_mib = 16777216\n",
            "[access_log]\nline_rate_per_sec_per_ip = 0\nline_burst_per_ip = 0\n",
        ]);
    }

    #[test]
    fn アクセスログにリバースプロキシのアドレスのみ残る設定に警告を出す() {
        let warns = |server: &str| {
            let text = format!("{server}[access_log]\nenabled = true\ndir = \"log\"\n");
            let config = Config::from_toml(&text).unwrap_or_else(|e| panic!("{text:?}: {e}"));
            let mut warnings = config.warnings().into_iter();
            warnings.any(|warning| warning.contains("the access log"))
        };
        assert!(warns(""));
        assert!(!warns("[server]\nlisten = \"0.0.0.0:7777\"\n"));
        assert!(!warns(
            "[server]\nclient_ip_header = \"x-real-ip\"\ntrusted_proxies = [\"127.0.0.1\"]\n"
        ));
    }
}
