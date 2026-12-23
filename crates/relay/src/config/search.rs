use std::path::PathBuf;

use serde::Deserialize;

use super::{Config, ConfigError, MIB, invalid};

const SEARCH_FOLDER: &str = "search";
const MAX_SEARCH_MEMORY_MIB: usize = 1024;
const MAX_SEARCH_QUERY_BYTES: usize = 4096;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Search {
    pub enabled: bool,
    pub path: PathBuf,
    pub kinds: Vec<u16>,
    pub memory_mib: usize,
    pub max_query_bytes: usize,
    pub max_candidates: usize,
}

impl Default for Search {
    fn default() -> Self {
        Self {
            enabled: false,
            path: PathBuf::new(),
            kinds: vec![1, 30023],
            memory_mib: 16,
            max_query_bytes: 256,
            max_candidates: 10_000,
        }
    }
}

impl Config {
    pub(super) fn validate_search(&self) -> Result<(), ConfigError> {
        let search = &self.search;
        let is_in_range = |value: usize, most: usize| (1..=most).contains(&value);
        if search.kinds.is_empty() {
            return invalid("search.kinds must have at least one entry");
        }
        if !is_in_range(search.memory_mib, MAX_SEARCH_MEMORY_MIB) {
            return invalid(format!(
                "search.memory_mib must be between 1 and {MAX_SEARCH_MEMORY_MIB}"
            ));
        }
        if !is_in_range(search.max_query_bytes, MAX_SEARCH_QUERY_BYTES) {
            return invalid(format!(
                "search.max_query_bytes must be between 1 and {MAX_SEARCH_QUERY_BYTES}"
            ));
        }
        if search.max_candidates == 0 {
            return invalid("search.max_candidates must be at least 1");
        }
        Ok(())
    }

    pub fn search_path(&self) -> PathBuf {
        if self.search.path.as_os_str().is_empty() {
            self.storage.path.join(SEARCH_FOLDER)
        } else {
            self.search.path.clone()
        }
    }

    pub fn search_memory(&self) -> usize {
        self.search.memory_mib.saturating_mul(MIB)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::config::tests::{assert_invalid, assert_valid};

    #[test]
    fn 検索の設定の範囲を確認する() {
        assert_invalid(&[
            "[search]\nkinds = []\n",
            "[search]\nmemory_mib = 0\n",
            "[search]\nmemory_mib = 1025\n",
            "[search]\nmax_query_bytes = 0\n",
            "[search]\nmax_query_bytes = 4097\n",
            "[search]\nmax_candidates = 0\n",
            "[server]\nworkers = 4\n[storage]\nquery_threads = 2\nmax_readers = 7\n[search]\nenabled = true\n",
        ]);
        assert_valid(&[
            "[search]\nmemory_mib = 1\nmax_query_bytes = 4096\nkinds = [1]\n",
            "[server]\nworkers = 4\n[storage]\nquery_threads = 2\nmax_readers = 8\n[search]\nenabled = true\n",
        ]);
    }

    #[test]
    fn 検索インデックスの保存先が空ならデータディレクトリ配下になる() {
        let mut config = Config::default();
        config.storage.path = PathBuf::from("data/other");
        assert_eq!(config.search_path(), Path::new("data/other/search"));
        config.search.path = PathBuf::from("data/index");
        assert_eq!(config.search_path(), Path::new("data/index"));
    }
}
