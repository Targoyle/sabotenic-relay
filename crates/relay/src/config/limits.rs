use std::collections::BTreeMap;

use sabotenic_proto::KIND_DELETION;
use serde::{Deserialize, Deserializer};

use super::{Config, ConfigError, MIB, check_interval, invalid};
use crate::backlog::HOPELESS_MULTIPLE;
use crate::load::Load;

const MAX_SUBSCRIPTION_MEMORY_MIB: usize = 1024 * 1024;
const MAX_SEND_MEMORY_MIB: usize = 1024 * 1024;
const SUBSCRIPTION_MEMORY_MULTIPLE_OF_NETWORK: usize = 2;
const LARGEST_MESSAGES_IN_SEND_BUFFER: usize = 4;
const ID_BITS: u32 = 256;
const MAX_ALLOWED_KINDS: usize = 256;
const MAX_KINDS_WITH_OWN_CONTENT_LENGTH: usize = 256;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    pub max_connections: usize,
    pub max_connections_per_ip: usize,
    pub handshake_timeout_secs: u64,
    pub ping_interval_secs: u64,
    pub idle_timeout_secs: u64,
    pub message_timeout_secs: u64,
    pub max_http_head_bytes: usize,
    pub max_message_bytes: usize,
    pub max_event_tags: usize,
    pub max_subscriptions: usize,
    pub max_subid_length: usize,
    pub max_filters: usize,
    pub max_filter_values: usize,
    pub max_filter_values_per_request: usize,
    pub max_filter_values_per_connection: usize,
    pub max_filter_values_per_ip: usize,
    pub max_subscription_memory_mib: usize,
    pub max_subscription_memory_percent_per_ip: usize,
    pub max_limit: u64,
    pub default_limit: u64,
    pub created_at_past_secs: u64,
    pub created_at_future_secs: u64,
    #[serde(deserialize_with = "distinct_kinds")]
    pub allowed_kinds: Vec<u16>,
    pub max_content_length: usize,
    #[serde(deserialize_with = "limits_by_kind")]
    pub max_content_length_by_kind: BTreeMap<u16, usize>,
    pub refuse_data_urls: bool,
    pub min_pow_difficulty: u32,
    pub send_buffer_bytes: usize,
    pub send_buffer_grace_secs: u64,
    pub max_send_memory_mib: usize,
    pub event_rate_per_sec: u32,
    pub event_burst: u32,
    pub req_rate_per_sec: u32,
    pub req_burst: u32,
    pub write_cost_per_sec_per_ip: u32,
    pub write_cost_burst_per_ip: u32,
    pub max_stored_mib_per_day_per_ip: u32,
    pub ipv6_48_limit_multiple: u32,
}

fn distinct_kinds<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u16>, D::Error> {
    let mut kinds = Vec::<u16>::deserialize(deserializer)?;
    kinds.sort_unstable();
    kinds.dedup();
    Ok(kinds)
}

fn limits_by_kind<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<u16, usize>, D::Error> {
    BTreeMap::<String, usize>::deserialize(deserializer)?
        .into_iter()
        .map(|(key, limit)| {
            key.parse::<u16>()
                .ok()
                .filter(|kind| kind.to_string() == key)
                .map(|kind| (kind, limit))
                .ok_or_else(|| {
                    serde::de::Error::custom(format!(
                        "each key must be an event kind, an integer from 0 to {}: {key:?}",
                        u16::MAX
                    ))
                })
        })
        .collect()
}

impl Limits {
    pub fn max_content_length_of(&self, kind: u16) -> Option<usize> {
        let max = self
            .max_content_length_by_kind
            .get(&kind)
            .copied()
            .unwrap_or(self.max_content_length);
        (max != 0).then_some(max)
    }

    pub(crate) fn max_load_per_source(&self) -> Load {
        let percent = self.max_subscription_memory_percent_per_ip;
        Load {
            values: match self.max_filter_values_per_ip {
                0 => usize::MAX,
                max => max,
            },
            bytes: match percent {
                0 => usize::MAX,
                percent => (self.max_subscription_memory() / 100).saturating_mul(percent),
            },
        }
    }

    pub(crate) fn sums_up_ipv6_networks(&self) -> bool {
        self.ipv6_48_limit_multiple != 0
    }

    pub(crate) fn max_load_per_network(&self) -> Load {
        let bytes_per_source = self.max_load_per_source().bytes;
        Load {
            values: usize::MAX,
            bytes: bytes_per_source.saturating_mul(SUBSCRIPTION_MEMORY_MULTIPLE_OF_NETWORK),
        }
    }

    pub fn max_subscription_memory(&self) -> usize {
        self.max_subscription_memory_mib.saturating_mul(MIB)
    }
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_connections: 4096,
            max_connections_per_ip: 32,
            handshake_timeout_secs: 10,
            ping_interval_secs: 60,
            idle_timeout_secs: 180,
            message_timeout_secs: 60,
            max_http_head_bytes: 8192,
            max_message_bytes: 128 * 1024,
            max_event_tags: 2000,
            max_subscriptions: 20,
            max_subid_length: 64,
            max_filters: 10,
            max_filter_values: 2000,
            max_filter_values_per_request: 5000,
            max_filter_values_per_connection: 20_000,
            max_filter_values_per_ip: 100_000,
            max_subscription_memory_mib: 256,
            max_subscription_memory_percent_per_ip: 12,
            max_limit: 500,
            default_limit: 500,
            created_at_past_secs: 0,
            created_at_future_secs: 900,
            allowed_kinds: Vec::new(),
            max_content_length: 0,
            max_content_length_by_kind: BTreeMap::new(),
            refuse_data_urls: false,
            min_pow_difficulty: 0,
            send_buffer_bytes: 2 * 1024 * 1024,
            send_buffer_grace_secs: 5,
            max_send_memory_mib: 256,
            event_rate_per_sec: 10,
            event_burst: 50,
            req_rate_per_sec: 20,
            req_burst: 100,
            write_cost_per_sec_per_ip: 500,
            write_cost_burst_per_ip: 20_000,
            max_stored_mib_per_day_per_ip: 64,
            ipv6_48_limit_multiple: 8,
        }
    }
}

impl Config {
    pub(super) fn validate_limits(&self) -> Result<(), ConfigError> {
        let l = &self.limits;
        for (name, secs) in [
            ("limits.handshake_timeout_secs", l.handshake_timeout_secs),
            ("limits.ping_interval_secs", l.ping_interval_secs),
            ("limits.idle_timeout_secs", l.idle_timeout_secs),
            ("limits.message_timeout_secs", l.message_timeout_secs),
            ("limits.send_buffer_grace_secs", l.send_buffer_grace_secs),
        ] {
            check_interval(name, secs)?;
        }

        if l.max_connections == 0 {
            return invalid("limits.max_connections must be at least 1");
        }
        if l.handshake_timeout_secs == 0 {
            return invalid("limits.handshake_timeout_secs must be at least 1");
        }
        if l.ping_interval_secs == 0 || l.idle_timeout_secs <= l.ping_interval_secs {
            return invalid(
                "limits.ping_interval_secs must be at least 1, and limits.idle_timeout_secs must be greater than it",
            );
        }
        if l.message_timeout_secs == 0 {
            return invalid("limits.message_timeout_secs must be at least 1");
        }
        if l.max_http_head_bytes < 512 {
            return invalid("limits.max_http_head_bytes must be at least 512");
        }
        if l.max_message_bytes < 1024 {
            return invalid("limits.max_message_bytes must be at least 1024");
        }
        if l.max_subscriptions == 0 || l.max_filters == 0 || l.max_filter_values == 0 {
            return invalid(
                "limits.max_subscriptions, limits.max_filters and limits.max_filter_values must be at least 1",
            );
        }
        if l.max_filter_values_per_request < l.max_filter_values
            || l.max_filter_values_per_connection < l.max_filter_values_per_request
        {
            return invalid(
                "limits.max_filter_values, limits.max_filter_values_per_request and limits.max_filter_values_per_connection must be equal or increase in this order",
            );
        }
        if l.max_filter_values_per_ip != 0
            && l.max_filter_values_per_ip < l.max_filter_values_per_connection
        {
            return invalid(
                "limits.max_filter_values_per_ip must be 0 or at least limits.max_filter_values_per_connection",
            );
        }
        if l.max_subscription_memory_mib == 0
            || l.max_subscription_memory_mib > MAX_SUBSCRIPTION_MEMORY_MIB
        {
            return invalid(format!(
                "limits.max_subscription_memory_mib must be between 1 and {MAX_SUBSCRIPTION_MEMORY_MIB}"
            ));
        }
        if l.max_subscription_memory_percent_per_ip > 100 {
            return invalid(
                "limits.max_subscription_memory_percent_per_ip must be between 0 and 100",
            );
        }
        if l.max_subid_length == 0 || l.max_subid_length > 64 {
            return invalid("limits.max_subid_length must be between 1 and 64 (NIP-01)");
        }
        if l.max_limit == 0 || l.default_limit == 0 || l.default_limit > l.max_limit {
            return invalid(
                "limits.max_limit must be at least 1, and limits.default_limit must be between 1 and limits.max_limit",
            );
        }
        if l.allowed_kinds.len() > MAX_ALLOWED_KINDS {
            return invalid(format!(
                "limits.allowed_kinds must have at most {MAX_ALLOWED_KINDS} entries"
            ));
        }
        if l.max_content_length_by_kind.len() > MAX_KINDS_WITH_OWN_CONTENT_LENGTH {
            return invalid(format!(
                "limits.max_content_length_by_kind must not have more than {MAX_KINDS_WITH_OWN_CONTENT_LENGTH} entries"
            ));
        }
        if l.min_pow_difficulty > ID_BITS {
            return invalid(format!(
                "limits.min_pow_difficulty must be at most {ID_BITS}"
            ));
        }
        let least_send_buffer = l
            .max_message_bytes
            .saturating_mul(LARGEST_MESSAGES_IN_SEND_BUFFER);
        if l.send_buffer_bytes < least_send_buffer {
            return invalid(format!(
                "limits.send_buffer_bytes must be at least {LARGEST_MESSAGES_IN_SEND_BUFFER} times limits.max_message_bytes ({least_send_buffer})"
            ));
        }
        if l.send_buffer_grace_secs == 0 {
            return invalid("limits.send_buffer_grace_secs must be at least 1");
        }
        let least_send_memory = l
            .send_buffer_bytes
            .saturating_mul(HOPELESS_MULTIPLE)
            .saturating_add(self.storage.write_queue_bytes);
        if self.max_send_memory() < least_send_memory || l.max_send_memory_mib > MAX_SEND_MEMORY_MIB
        {
            return invalid(format!(
                "limits.max_send_memory_mib must be at least {HOPELESS_MULTIPLE} times limits.send_buffer_bytes plus storage.write_queue_bytes ({} MiB) and at most {MAX_SEND_MEMORY_MIB}",
                least_send_memory.div_ceil(MIB)
            ));
        }
        if (l.event_rate_per_sec == 0) != (l.event_burst == 0) {
            return invalid(
                "limits.event_rate_per_sec and limits.event_burst must both be 0 or both be at least 1",
            );
        }
        if (l.req_rate_per_sec == 0) != (l.req_burst == 0) {
            return invalid(
                "limits.req_rate_per_sec and limits.req_burst must both be 0 or both be at least 1",
            );
        }
        if (l.write_cost_per_sec_per_ip == 0) != (l.write_cost_burst_per_ip == 0) {
            return invalid(
                "limits.write_cost_per_sec_per_ip and limits.write_cost_burst_per_ip must both be 0 or both be at least 1",
            );
        }
        Ok(())
    }

    pub(super) fn limits_warnings(&self) -> Vec<&'static str> {
        let kinds = &self.limits.allowed_kinds;
        let refuses_deletions = !kinds.is_empty() && !kinds.contains(&KIND_DELETION);
        (self.nips.nip09 && refuses_deletions)
            .then_some(
                "limits.allowed_kinds does not include kind 5; authors cannot request deletion of their events, although nips.nip09 is enabled",
            )
            .into_iter()
            .collect()
    }

    pub fn max_send_memory(&self) -> usize {
        self.limits.max_send_memory_mib.saturating_mul(MIB)
    }

    pub fn max_subscription_memory(&self) -> usize {
        self.limits.max_subscription_memory()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::tests::{assert_invalid, assert_valid};

    #[test]
    fn 上限の設定の組み合わせを確認する() {
        assert_invalid(&[
            "[limits]\nmax_subid_length = 65\n",
            "[limits]\nmax_limit = 10\ndefault_limit = 11\n",
            "[limits]\nping_interval_secs = 60\nidle_timeout_secs = 60\n",
            "[limits]\nevent_rate_per_sec = 0\n",
            "[limits]\nwrite_cost_per_sec_per_ip = 0\n",
            "[limits]\nwrite_cost_burst_per_ip = 0\n",
            "[limits]\nmin_pow_difficulty = 257\n",
            "[limits]\nsend_buffer_bytes = 1024\n",
            "[limits]\nsend_buffer_bytes = 524287\n",
            "[limits]\nsend_buffer_grace_secs = 0\n",
            "[limits]\nmax_send_memory_mib = 23\n",
            "[limits]\nmax_send_memory_mib = 1048577\n",
            "[limits]\nmax_subscription_memory_mib = 0\n",
            "[limits]\nmax_subscription_memory_percent_per_ip = 101\n",
            "[limits]\nmessage_timeout_secs = 0\n",
            "[limits]\nidle_timeout_secs = 9223372036854775807\n",
            "[limits]\nmax_filter_values_per_request = 1999\n",
            "[limits]\nmax_filter_values_per_connection = 4999\n",
            "[limits]\nmax_filter_values_per_ip = 19999\n",
        ]);
        assert_valid(&[
            "[limits]\nevent_rate_per_sec = 0\nevent_burst = 0\n",
            "[limits]\nsend_buffer_bytes = 524288\n",
            "[limits]\nwrite_cost_per_sec_per_ip = 0\nwrite_cost_burst_per_ip = 0\n",
            "[limits]\nmax_stored_mib_per_day_per_ip = 0\nipv6_48_limit_multiple = 0\n",
            "[limits]\nmax_filter_values_per_ip = 0\n",
            "[limits]\nmax_filter_values_per_ip = 20000\n",
            "[limits]\nmax_subscription_memory_percent_per_ip = 0\n",
            "[limits]\nmax_subscription_memory_percent_per_ip = 100\n",
            "[limits]\nmax_send_memory_mib = 24\n",
        ]);
    }

    #[test]
    fn 接続元_1_つの上限は_値の数と_全体のメモリに対する割合から決まり_0_なら無制限になる() {
        let of = |max_values, mib, percent| {
            let limits = Limits {
                max_filter_values_per_ip: max_values,
                max_subscription_memory_mib: mib,
                max_subscription_memory_percent_per_ip: percent,
                ..Limits::default()
            };
            limits.max_load_per_source()
        };
        let load = |values, bytes| Load { values, bytes };
        assert_eq!(of(20_000, 100, 12), load(20_000, 12 * MIB));
        assert_eq!(of(20_000, 100, 100), load(20_000, 100 * MIB));
        assert_eq!(of(0, 100, 1), load(usize::MAX, MIB));
        assert_eq!(of(20_000, 100, 0), load(20_000, usize::MAX));
        assert_eq!(of(0, 100, 0), Load::UNLIMITED);
    }

    #[test]
    fn ネットワークの購読のメモリは_接続元_1_つの_2_倍まで許し_値の数は制限しない() {
        let bytes = |percent| {
            let limits = Limits {
                max_subscription_memory_percent_per_ip: percent,
                ..Limits::default()
            };
            let of_network = limits.max_load_per_network();
            assert_eq!(of_network.values, usize::MAX);
            (limits.max_load_per_source().bytes, of_network.bytes)
        };
        let of_source = 256 * MIB / 100 * 12;
        assert_eq!(bytes(12), (of_source, of_source * 2));
        assert_eq!(bytes(0), (usize::MAX, usize::MAX));
    }

    #[test]
    fn 許可する_kind_は_重複をまとめ_範囲と数を確認する() {
        let read = |kinds: &str| Config::from_toml(&format!("[limits]\nallowed_kinds = {kinds}\n"));
        let allowed = |kinds: &str| read(kinds).unwrap().limits.allowed_kinds;
        assert!(allowed("[]").is_empty());
        assert_eq!(allowed("[7, 1, 0, 1, 65535, 7]"), [0, 1, 7, 65535]);
        for bad in ["[-1]", "[65536]", "[1.0]", "[\"1\"]", "1"] {
            assert!(matches!(read(bad), Err(ConfigError::Parse(_))), "{bad}");
        }
        let first = |count: usize| format!("{:?}", (0..count).collect::<Vec<_>>());
        assert_eq!(allowed(&first(MAX_ALLOWED_KINDS)).len(), MAX_ALLOWED_KINDS);
        assert!(matches!(
            read(&first(MAX_ALLOWED_KINDS + 1)),
            Err(ConfigError::Invalid(_))
        ));
    }

    #[test]
    fn 削除依頼に対応したまま_許可する_kind_から外すと警告する() {
        let warns = |text: &str| {
            let config = Config::from_toml(text).unwrap();
            let mut warnings = config.warnings().into_iter();
            warnings.any(|warning| warning.contains("does not include kind 5"))
        };
        assert!(warns("[limits]\nallowed_kinds = [0, 1]\n"));
        assert!(!warns("[limits]\nallowed_kinds = [0, 1, 5]\n"));
        assert!(!warns("[limits]\nallowed_kinds = []\n"));
        assert!(!warns(
            "[nips]\nnip09 = false\n[limits]\nallowed_kinds = [0, 1]\n"
        ));
    }

    #[test]
    fn 本文の長さの上限は_kind_ごとの値が_全体の値を置き換え_0_なら無制限になる() {
        let limits = Config::from_toml(
            "[limits]\nmax_content_length = 50\n[limits.max_content_length_by_kind]\n0 = 0\n1 = 10\n65535 = 70\n",
        )
        .unwrap()
        .limits;
        for (kind, max) in [
            (0, None),
            (1, Some(10)),
            (65535, Some(70)),
            (2, Some(50)),
            (30023, Some(50)),
        ] {
            assert_eq!(limits.max_content_length_of(kind), max, "{kind}");
        }
        assert_eq!(Limits::default().max_content_length_of(1), None);
    }

    #[test]
    fn 本文の長さの上限の表は_キーの書き方と範囲と数を確認する() {
        let read = |entries: &str| {
            Config::from_toml(&format!("[limits.max_content_length_by_kind]\n{entries}\n"))
        };
        let table = |entries: &str| read(entries).unwrap().limits.max_content_length_by_kind;
        assert!(table("").is_empty());
        assert_eq!(table("7 = 3\n\"1\" = 2"), [(1, 2), (7, 3)].into());
        for bad in [
            "65536 = 1",
            "-1 = 1",
            "01 = 1",
            "\"+1\" = 1",
            "\" 1\" = 1",
            "\"\" = 1",
            "1.5 = 1",
            "note = 1",
            "allowed_kinds = 1",
            "1 = -1",
            "1 = 1.0",
            "1 = \"1\"",
            "1 = 1\n1 = 2",
        ] {
            assert!(matches!(read(bad), Err(ConfigError::Parse(_))), "{bad}");
        }
        let first = |count: usize| -> String { (0..count).map(|i| format!("{i} = 1\n")).collect() };
        let most = MAX_KINDS_WITH_OWN_CONTENT_LENGTH;
        assert_eq!(table(&first(most)).len(), most);
        assert!(matches!(
            read(&first(most + 1)),
            Err(ConfigError::Invalid(_))
        ));
    }
}
