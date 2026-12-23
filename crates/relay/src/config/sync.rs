use sabotenic_negentropy::FrameLimit;
use serde::Deserialize;

use super::{Config, ConfigError, MIB, check_interval, invalid};

const MAX_RECORDS: usize = 10_000_000;
const MAX_MEMORY_MIB: usize = 1024 * 1024;
const MAX_MESSAGE_BYTES: usize = 1024 * 1024;
const LARGEST_RECORD_BYTES: usize = 41;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Sync {
    pub max_records: usize,
    pub max_syncs_per_connection: usize,
    pub max_memory_mib: usize,
    pub max_memory_per_ip_mib: usize,
    pub max_request_bytes: usize,
    pub max_response_bytes: usize,
    pub idle_timeout_secs: u64,
}

impl Default for Sync {
    fn default() -> Self {
        Self {
            max_records: 500_000,
            max_syncs_per_connection: 8,
            max_memory_mib: 128,
            max_memory_per_ip_mib: 48,
            max_request_bytes: 65_536,
            max_response_bytes: 60_000,
            idle_timeout_secs: 120,
        }
    }
}

impl Config {
    pub(super) fn validate_sync(&self) -> Result<(), ConfigError> {
        let sync = &self.sync;
        check_interval("sync.idle_timeout_secs", sync.idle_timeout_secs)?;
        if sync.idle_timeout_secs == 0 || sync.max_syncs_per_connection == 0 {
            return invalid(
                "sync.idle_timeout_secs and sync.max_syncs_per_connection must be at least 1",
            );
        }
        if !(1..=MAX_RECORDS).contains(&sync.max_records) {
            return invalid(format!(
                "sync.max_records must be between 1 and {MAX_RECORDS}"
            ));
        }
        let of_full_set = (sync.max_records * LARGEST_RECORD_BYTES).div_ceil(MIB);
        if sync.max_memory_mib < of_full_set || sync.max_memory_mib > MAX_MEMORY_MIB {
            return invalid(format!(
                "sync.max_memory_mib must hold sync.max_records ({of_full_set} MiB) and be at most {MAX_MEMORY_MIB}"
            ));
        }
        if sync.max_memory_per_ip_mib != 0 && sync.max_memory_per_ip_mib < of_full_set {
            return invalid(format!(
                "sync.max_memory_per_ip_mib must be 0 or hold sync.max_records ({of_full_set} MiB)"
            ));
        }
        for (name, bytes) in [
            ("sync.max_request_bytes", sync.max_request_bytes),
            ("sync.max_response_bytes", sync.max_response_bytes),
        ] {
            if !(FrameLimit::MIN..=MAX_MESSAGE_BYTES).contains(&bytes) {
                return invalid(format!(
                    "{name} must be between {} and {MAX_MESSAGE_BYTES}",
                    FrameLimit::MIN
                ));
            }
        }
        Ok(())
    }

    pub fn max_sync_memory(&self) -> usize {
        self.sync.max_memory_mib.saturating_mul(MIB)
    }

    pub fn max_sync_memory_per_ip(&self) -> usize {
        self.sync.max_memory_per_ip_mib.saturating_mul(MIB)
    }
}

#[cfg(test)]
mod tests {
    use sabotenic_negentropy::ItemSetBuilder;

    use super::*;
    use crate::config::tests::{assert_invalid, assert_valid};

    #[test]
    fn 同期の設定の範囲を確認する() {
        assert_invalid(&[
            "[sync]\nmax_records = 0\n",
            "[sync]\nmax_records = 10000001\nmax_memory_mib = 1000\nmax_memory_per_ip_mib = 0\n",
            "[sync]\nmax_syncs_per_connection = 0\n",
            "[sync]\nidle_timeout_secs = 0\n",
            "[sync]\nidle_timeout_secs = 31622401\n",
            "[sync]\nmax_request_bytes = 193\n",
            "[sync]\nmax_response_bytes = 193\n",
            "[sync]\nmax_response_bytes = 1048577\n",
        ]);
        assert_valid(&[
            "[sync]\nmax_request_bytes = 194\nmax_response_bytes = 194\n",
            "[sync]\nmax_records = 10000000\nmax_memory_mib = 400\nmax_memory_per_ip_mib = 0\n",
        ]);
    }

    #[test]
    fn 上限件数の集合が収まらないメモリの上限をエラーにする() {
        assert_invalid(&[
            "[sync]\nmax_records = 1000000\nmax_memory_mib = 39\nmax_memory_per_ip_mib = 0\n",
            "[sync]\nmax_records = 1000000\nmax_memory_per_ip_mib = 39\n",
        ]);
        assert_valid(&[
            "[sync]\nmax_records = 1000000\nmax_memory_mib = 40\nmax_memory_per_ip_mib = 40\n",
        ]);
        let mut items = ItemSetBuilder::new(1000);
        for second in 0..1000 {
            items
                .add(u64::from(u32::MAX) + 1 + second, [0; 32])
                .unwrap();
        }
        assert!(items.memory_usage() <= 1000 * LARGEST_RECORD_BYTES);
        assert!(items.build().memory_usage() <= 1000 * LARGEST_RECORD_BYTES);
    }
}
