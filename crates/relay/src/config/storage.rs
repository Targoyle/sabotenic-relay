use std::path::PathBuf;

use sabotenic_store::StoreOptions;
use serde::Deserialize;

use super::{Config, ConfigError, MIB, check_interval, invalid};

const BYTES_PER_WRITE_UNIT: usize = 4096;
const WRITE_ROUNDS_KEPT_FREE: usize = 4;
const WRITER_READERS: usize = 1;
const MAX_WRITE_QUEUE_BYTES: usize = 1024 * 1024 * 1024;
const MAX_COMMIT_INTERVAL_MS: u64 = 1000;
const INDEXER_READERS: usize = 1;
const METRICS_READERS: usize = 1;
const PUBLISHER_READERS: usize = 1;
const MANAGEMENT_READERS: usize = 1;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Storage {
    pub path: PathBuf,
    pub map_size_mib: usize,
    pub reserved_size_mib: usize,
    pub max_deletion_marks: u64,
    pub max_vanish_marks: u64,
    pub max_vanished_wraps: u64,
    pub durability: Durability,
    pub read_ahead: bool,
    pub query_threads: usize,
    pub max_readers: u32,
    pub write_budget: usize,
    pub commit_interval_ms: u64,
    pub expiration_sweep_secs: u64,
    pub query_budget: usize,
    pub query_slice_bytes: usize,
    pub max_query_effort: u64,
    pub write_queue_bytes: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Durability {
    #[default]
    Full,
    NoMetaSync,
    NoSync,
}

impl Default for Storage {
    fn default() -> Self {
        Self {
            path: PathBuf::from("data/db"),
            map_size_mib: 1024,
            reserved_size_mib: 0,
            max_deletion_marks: 1_000_000,
            max_vanish_marks: 100_000,
            max_vanished_wraps: 1_000_000,
            durability: Durability::Full,
            read_ahead: true,
            query_threads: 2,
            max_readers: 126,
            write_budget: 4096,
            commit_interval_ms: 5,
            expiration_sweep_secs: 60,
            query_budget: 512,
            query_slice_bytes: 64 * 1024,
            max_query_effort: 2_000_000,
            write_queue_bytes: 16 * 1024 * 1024,
        }
    }
}

impl Config {
    pub(super) fn validate_storage(&self) -> Result<(), ConfigError> {
        let s = &self.storage;
        if s.map_size_mib == 0 || s.map_size_mib > 16 * 1024 * 1024 {
            return invalid("storage.map_size_mib must be between 1 and 16777216");
        }
        if s.query_threads == 0 || s.query_threads > 256 {
            return invalid("storage.query_threads must be between 1 and 256");
        }
        let mut other_readers = WRITER_READERS;
        if self.nips.nip50 {
            other_readers += INDEXER_READERS;
        }
        if self.metrics.are_reported() {
            other_readers += METRICS_READERS;
        }
        if !self.server.secret_key_file.as_os_str().is_empty() {
            other_readers += PUBLISHER_READERS;
            if self.nips.nip86 {
                other_readers += MANAGEMENT_READERS;
            }
        }
        let readers_in_use = self.worker_count() + s.query_threads + other_readers;
        if usize::try_from(s.max_readers).is_ok_and(|max| max < readers_in_use) {
            return invalid(format!(
                "storage.max_readers must be at least the number of workers plus storage.query_threads plus {other_readers} ({readers_in_use})"
            ));
        }
        if s.reserved_size_mib > s.map_size_mib / 2 {
            return invalid(
                "storage.reserved_size_mib must be at most half of storage.map_size_mib",
            );
        }
        let max_write_budget = self.max_write_budget();
        if s.write_budget == 0 || s.write_budget > max_write_budget {
            return invalid(format!(
                "storage.write_budget must be between 1 and {max_write_budget} (the upper bound depends on the space reserved for cleanup)"
            ));
        }
        if s.commit_interval_ms > MAX_COMMIT_INTERVAL_MS {
            return invalid(format!(
                "storage.commit_interval_ms must be at most {MAX_COMMIT_INTERVAL_MS}"
            ));
        }
        if s.expiration_sweep_secs == 0 {
            return invalid("storage.expiration_sweep_secs must be at least 1");
        }
        check_interval("storage.expiration_sweep_secs", s.expiration_sweep_secs)?;
        if s.query_budget == 0 {
            return invalid("storage.query_budget must be at least 1");
        }
        if s.query_slice_bytes == 0 {
            return invalid("storage.query_slice_bytes must be at least 1");
        }
        let largest_message = self.limits.max_message_bytes;
        if s.write_queue_bytes < largest_message || s.write_queue_bytes > MAX_WRITE_QUEUE_BYTES {
            return invalid(format!(
                "storage.write_queue_bytes must be between limits.max_message_bytes and {MAX_WRITE_QUEUE_BYTES}"
            ));
        }
        Ok(())
    }

    pub fn map_size(&self) -> usize {
        self.storage.map_size_mib.saturating_mul(MIB)
    }

    pub fn reserved_size(&self) -> usize {
        match self.storage.reserved_size_mib {
            0 => StoreOptions::new(self.map_size()).reserved_size,
            mib => mib.saturating_mul(MIB),
        }
    }

    pub fn max_write_budget(&self) -> usize {
        self.reserved_size() / (WRITE_ROUNDS_KEPT_FREE * BYTES_PER_WRITE_UNIT)
    }
}

#[cfg(test)]
mod tests {
    use crate::config::Config;
    use crate::config::tests::{assert_invalid, assert_valid};

    #[test]
    fn 保存の設定の組み合わせを確認する() {
        assert_invalid(&[
            "[storage]\nmap_size_mib = 0\n",
            "[storage]\nquery_threads = 0\n",
            "[server]\nworkers = 4\n[storage]\nquery_threads = 2\nmax_readers = 7\n",
            "[storage]\nquery_slice_bytes = 0\n",
            "[storage]\nwrite_budget = 0\n",
            "[storage]\nwrite_budget = 8193\n",
            "[storage]\ncommit_interval_ms = 1001\n",
            "[storage]\nmap_size_mib = 64\n",
            "[storage]\nreserved_size_mib = 32\n",
            "[storage]\nreserved_size_mib = 513\n",
            "[storage]\nquery_budget = 0\n",
            "[storage]\nwrite_queue_bytes = 131071\n",
        ]);
        assert_valid(&[
            "[storage]\ndurability = \"no-meta-sync\"\n",
            "[storage]\ncommit_interval_ms = 0\n",
            "[storage]\ncommit_interval_ms = 1000\n",
            "[server]\nworkers = 4\n[storage]\nquery_threads = 2\nmax_readers = 8\n",
        ]);
    }

    #[test]
    fn 読み取りをするスレッドが増えるごとに_max_readers_の下限が_1_つずつ上がる() {
        const KEY: &str = "secret_key_file = \"relay.key\"\n";
        const SEARCH: &str = "[nips]\nnip50 = true\n";
        const SILENT: &str = "[metrics]\nlog_interval_secs = 0\n";
        const URL: &str = "public_url = \"wss://relay.example\"\n";
        let admin = "0a".repeat(32);
        let management = format!(
            "{SILENT}[nips]\nnip86 = true\n[management]\nadmins = [\"{admin}\"]\nstate_file = \"management.json\"\n"
        );
        let with_both = format!("{KEY}{URL}");
        for (server, others, least) in [
            ("", SILENT.to_owned(), 7),
            ("", String::new(), 8),
            (KEY, SILENT.to_owned(), 8),
            (KEY, String::new(), 9),
            (KEY, format!("{SEARCH}{SILENT}"), 9),
            (KEY, SEARCH.to_owned(), 10),
            (URL, management.clone(), 7),
            (&with_both, management, 9),
        ] {
            let read = |max_readers: u32| {
                Config::from_toml(&format!(
                    "[server]\nworkers = 4\n{server}[storage]\nquery_threads = 2\nmax_readers = {max_readers}\n{others}"
                ))
            };
            assert!(read(least).is_ok(), "{server}{others}");
            let error = read(least - 1).unwrap_err().to_string();
            assert!(error.contains("storage.max_readers"), "{error}");
            assert!(error.ends_with(&format!("({least})")), "{error}");
        }
    }
}
