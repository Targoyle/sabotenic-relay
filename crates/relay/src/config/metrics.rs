use std::time::Duration;

use serde::{Deserialize, Deserializer};

use super::server::check_socket_path;
use super::{Config, ConfigError, ListenAddress, SocketMode, check_interval, invalid};

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Metrics {
    pub log_interval_secs: u64,
    #[serde(deserialize_with = "optional_listen_address")]
    pub listen: Option<ListenAddress>,
    pub unix_socket_mode: SocketMode,
}

impl Default for Metrics {
    fn default() -> Self {
        Self {
            log_interval_secs: 600,
            listen: None,
            unix_socket_mode: SocketMode::OWNER_AND_GROUP,
        }
    }
}

impl Metrics {
    pub fn log_interval(&self) -> Option<Duration> {
        (self.log_interval_secs > 0).then(|| Duration::from_secs(self.log_interval_secs))
    }

    pub fn are_reported(&self) -> bool {
        self.log_interval_secs > 0 || self.listen.is_some()
    }
}

pub(super) fn optional_listen_address<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<ListenAddress>, D::Error> {
    let text = String::deserialize(deserializer)?;
    (!text.is_empty())
        .then(|| ListenAddress::try_from(text))
        .transpose()
        .map_err(serde::de::Error::custom)
}

impl Config {
    pub(super) fn validate_metrics(&self) -> Result<(), ConfigError> {
        check_interval("metrics.log_interval_secs", self.metrics.log_interval_secs)?;
        let Some(address) = &self.metrics.listen else {
            return Ok(());
        };
        check_socket_path("metrics.listen", address)?;
        let any_free_port = matches!(address, ListenAddress::Tcp(address) if address.port() == 0);
        if *address == self.server.listen && !any_free_port {
            return invalid("metrics.listen must differ from server.listen");
        }
        Ok(())
    }

    pub(super) fn metrics_warnings(&self) -> Vec<&'static str> {
        let is_reachable_from_outside = matches!(
            &self.metrics.listen,
            Some(ListenAddress::Tcp(address)) if !address.ip().to_canonical().is_loopback()
        );
        is_reachable_from_outside
            .then_some(
                "metrics.listen is neither a loopback address nor a Unix domain socket; anyone who can reach it can read the metrics without authentication",
            )
            .into_iter()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::tests::{assert_invalid, assert_valid};

    #[test]
    fn 計測値の設定の範囲と組み合わせを確認する() {
        assert_invalid(&[
            "[metrics]\nlog_interval_secs = 31622401\n",
            "[metrics]\nlisten = \"127.0.0.1:7777\"\n",
            "[server]\nlisten = \"[::1]:80\"\n[metrics]\nlisten = \"[::1]:80\"\n",
        ]);
        assert_valid(&[
            "[metrics]\nlog_interval_secs = 0\n",
            "[metrics]\nlog_interval_secs = 31622400\n",
            "[metrics]\nlisten = \"127.0.0.1:7778\"\n",
            "[server]\nlisten = \"127.0.0.1:0\"\n[metrics]\nlisten = \"127.0.0.1:0\"\n",
        ]);
        for bad in ["9100", "relay.example:9100", "unix:"] {
            let text = format!("[metrics]\nlisten = {bad:?}\n");
            assert!(
                matches!(Config::from_toml(&text), Err(ConfigError::Parse(_))),
                "{bad}"
            );
        }
    }

    #[test]
    fn 待ち受けは空なら開かず_間隔は_0_ならログを出さない() {
        let read = |text: &str| Config::from_toml(text).unwrap().metrics;
        let by_default = read("");
        assert_eq!(by_default.listen, None);
        assert_eq!(by_default.log_interval(), Some(Duration::from_secs(600)));
        assert!(by_default.are_reported());
        let silent = read("[metrics]\nlisten = \"\"\nlog_interval_secs = 0\n");
        assert_eq!(
            (silent.listen.as_ref(), silent.log_interval()),
            (None, None)
        );
        assert!(!silent.are_reported());
        let only_served = read("[metrics]\nlisten = \"127.0.0.1:1\"\nlog_interval_secs = 0\n");
        assert!(only_served.are_reported());
    }

    #[test]
    fn ほかのマシンから読める待ち受けに警告を出す() {
        let warns = |listen: &str| {
            let config = Config::from_toml(&format!("[metrics]\nlisten = {listen:?}\n")).unwrap();
            let mut warnings = config.warnings().into_iter();
            warnings.any(|warning| warning.contains("metrics.listen"))
        };
        assert!(!warns(""));
        assert!(!warns("127.0.0.1:9100"));
        assert!(!warns("[::1]:9100"));
        assert!(!warns("[::ffff:127.0.0.1]:9100"));
        assert!(warns("0.0.0.0:9100"));
        assert!(warns("[::]:9100"));
        assert!(warns("192.0.2.1:9100"));
        #[cfg(unix)]
        assert!(!warns("unix:metrics.sock"));
    }

    #[cfg(unix)]
    #[test]
    fn 公開用と同じソケットファイルや_使えないパスは設定エラーになる() {
        let too_long = format!("[metrics]\nlisten = \"unix:/{}\"\n", "x".repeat(200));
        assert_invalid(&[
            "[server]\nlisten = \"unix:a.sock\"\n[metrics]\nlisten = \"unix:a.sock\"\n",
            &too_long,
        ]);
        assert_valid(&[
            "[server]\nlisten = \"unix:a.sock\"\n[metrics]\nlisten = \"unix:b.sock\"\n",
        ]);
    }

    #[test]
    fn 計測値を読むスレッドの分の読み取り枠が要る() {
        let four_workers = "[server]\nworkers = 4\n[storage]\nquery_threads = 2\n";
        let read = |max_readers: u32, metrics: &str| {
            Config::from_toml(&format!(
                "{four_workers}max_readers = {max_readers}\n[metrics]\n{metrics}\n"
            ))
        };
        assert!(read(7, "").is_err());
        assert!(read(8, "").is_ok());
        assert!(read(7, "log_interval_secs = 0").is_ok());
        assert!(read(6, "log_interval_secs = 0").is_err());
    }
}
