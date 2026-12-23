use std::collections::BTreeMap;
use std::fmt::{self, Display, Formatter};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};

use sabotenic_geoip::CountryCode;
use sabotenic_store::StoreOptions;
use serde::{Deserialize, Deserializer};

use crate::backlog::HOPELESS_MULTIPLE;
use crate::icon::{Icon, IconError};

const MIB: usize = 1024 * 1024;
const MAX_SUBSCRIPTION_MEMORY_MIB: usize = 1024 * 1024;
const MAX_SEND_MEMORY_MIB: usize = 1024 * 1024;
const LARGEST_MESSAGES_IN_SEND_BUFFER: usize = 4;
const BYTES_PER_WRITE_UNIT: usize = 4096;
const WRITE_ROUNDS_KEPT_FREE: usize = 4;
const WRITER_READERS: usize = 1;
const MAX_WRITE_QUEUE_BYTES: usize = 1024 * 1024 * 1024;
const MAX_COMMIT_INTERVAL_MS: u64 = 1000;
const ID_BITS: u32 = 256;
const MAX_INTERVAL_SECS: u64 = 366 * 24 * 60 * 60;
const UNIX_SOCKET_PREFIX: &str = "unix:";
const SEARCH_FOLDER: &str = "search";
const INDEXER_READERS: usize = 1;
const MAX_SEARCH_MEMORY_MIB: usize = 1024;
const MAX_SEARCH_QUERY_BYTES: usize = 4096;
const OWNER_CAN_CONNECT: u32 = 0o600;
const MAX_HEADER_NAME_BYTES: usize = 64;
const MAX_ALLOWED_KINDS: usize = 256;
const MAX_KINDS_WITH_OWN_CONTENT_LENGTH: usize = 256;
const MAX_KEEP_DAYS: u32 = 36_500;
const MAX_ACCESS_LOG_FILE_MIB: u64 = 16 * 1024 * 1024;
pub const COUNTRY_NOT_KNOWN: &str = "XX";

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub server: Server,
    pub access: Access,
    pub storage: Storage,
    pub limits: Limits,
    pub search: Search,
    pub info: Info,
    pub web: Web,
    pub log: Log,
    pub access_log: AccessLog,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Server {
    pub listen: ListenAddress,
    pub unix_socket_mode: SocketMode,
    pub workers: usize,
    pub pin_workers: bool,
    pub client_ip_header: String,
    pub trusted_proxies: Vec<IpAddr>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub enum ListenAddress {
    Tcp(SocketAddr),
    Unix(PathBuf),
}

impl From<SocketAddr> for ListenAddress {
    fn from(address: SocketAddr) -> Self {
        Self::Tcp(address)
    }
}

impl TryFrom<String> for ListenAddress {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        match text.strip_prefix(UNIX_SOCKET_PREFIX) {
            Some("") => Err(format!("{UNIX_SOCKET_PREFIX} must be followed by a socket path")),
            Some(path) => Ok(Self::Unix(PathBuf::from(path))),
            None => text.parse().map(Self::Tcp).map_err(|_| {
                format!(
                    "listen address must be <address>:<port> or {UNIX_SOCKET_PREFIX}<path>: {text:?}"
                )
            }),
        }
    }
}

impl Display for ListenAddress {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tcp(address) => address.fmt(f),
            Self::Unix(path) => write!(f, "{UNIX_SOCKET_PREFIX}{}", path.display()),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Access {
    #[serde(deserialize_with = "country_codes")]
    pub allowed_countries: Vec<CountryCode>,
    pub country_header: String,
    pub geoip_database: PathBuf,
    pub unknown_country: UnknownCountry,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UnknownCountry {
    #[default]
    Deny,
    Allow,
}

impl Access {
    pub fn restricts_countries(&self) -> bool {
        !self.allowed_countries.is_empty()
    }

    fn uses_header(&self) -> bool {
        !self.country_header.is_empty()
    }

    fn uses_database(&self) -> bool {
        !self.geoip_database.as_os_str().is_empty()
    }
}

fn country_codes<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<CountryCode>, D::Error> {
    Vec::<String>::deserialize(deserializer)?
        .into_iter()
        .map(|text| {
            CountryCode::from_letters(text.as_bytes())
                .filter(|code| code.as_str() == text && text != COUNTRY_NOT_KNOWN)
                .ok_or_else(|| {
                    serde::de::Error::custom(format!(
                        "country code must be two uppercase letters from ISO 3166-1 ({COUNTRY_NOT_KNOWN} means an unknown country and cannot be used): {text:?}"
                    ))
                })
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct SocketMode(u32);

impl SocketMode {
    pub const OWNER_AND_GROUP: Self = Self(0o660);

    pub fn bits(self) -> u32 {
        let Self(bits) = self;
        bits
    }
}

impl TryFrom<String> for SocketMode {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        let is_three_octal_digits =
            text.len() == 3 && text.bytes().all(|b| matches!(b, b'0'..=b'7'));
        u32::from_str_radix(&text, 8)
            .ok()
            .filter(|bits| is_three_octal_digits && bits & OWNER_CAN_CONNECT == OWNER_CAN_CONNECT)
            .map(Self)
            .ok_or_else(|| {
                format!(
                    "socket mode must be three octal digits and let the owner read and write (6 in the first digit): {text:?}"
                )
            })
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Storage {
    pub path: PathBuf,
    pub map_size_mib: usize,
    pub reserved_size_mib: usize,
    pub max_deletion_marks: u64,
    pub durability: Durability,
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
}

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

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Info {
    pub name: String,
    pub description: String,
    pub pubkey: String,
    pub contact: String,
    pub software: String,
    pub icon: String,
    pub banner: String,
    pub restricted_writes: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Web {
    pub search_page: bool,
    pub icon: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Log {
    pub level: LogLevel,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Error,
    Warn,
    #[default]
    Info,
    Debug,
    Trace,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AccessLog {
    pub enabled: bool,
    pub dir: PathBuf,
    pub keep_days: u32,
    pub max_file_size_mib: u64,
    pub queries: bool,
}

impl Default for AccessLog {
    fn default() -> Self {
        Self {
            enabled: false,
            dir: PathBuf::new(),
            keep_days: 0,
            max_file_size_mib: 1024,
            queries: false,
        }
    }
}

impl Default for Server {
    fn default() -> Self {
        Self {
            listen: SocketAddr::from(([127, 0, 0, 1], 7777)).into(),
            unix_socket_mode: SocketMode::OWNER_AND_GROUP,
            workers: 0,
            pin_workers: false,
            client_ip_header: String::new(),
            trusted_proxies: Vec::new(),
        }
    }
}

impl Default for Storage {
    fn default() -> Self {
        Self {
            path: PathBuf::from("data/db"),
            map_size_mib: 1024,
            reserved_size_mib: 0,
            max_deletion_marks: 1_000_000,
            durability: Durability::Full,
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
        }
    }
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

impl Default for Info {
    fn default() -> Self {
        Self {
            name: "sabotenic-relay".to_owned(),
            description: String::new(),
            pubkey: String::new(),
            contact: String::new(),
            software: String::new(),
            icon: String::new(),
            banner: String::new(),
            restricted_writes: false,
        }
    }
}

impl Default for Log {
    fn default() -> Self {
        Self {
            level: LogLevel::Info,
        }
    }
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
        let config: Self = toml::from_str(text)?;
        config.validate()?;
        Ok(config)
    }

    pub fn check_files(&self) -> Result<(), ConfigError> {
        Icon::load(&self.web)?;
        Ok(())
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        let invalid = |message: &str| Err(ConfigError::Invalid(message.to_owned()));
        let s = &self.storage;
        let l = &self.limits;

        if self.server.workers > 1024 {
            return invalid("server.workers must be at most 1024");
        }
        self.validate_socket_path()?;
        let header = &self.server.client_ip_header;
        if !is_lowercase_header_name(header) {
            return invalid(
                "server.client_ip_header must be empty or a lowercase header name (letters, digits and -, at most 64 characters)",
            );
        }
        let is_on_port = matches!(self.server.listen, ListenAddress::Tcp(_));
        if is_on_port && !header.is_empty() && self.server.trusted_proxies.is_empty() {
            return invalid(
                "server.trusted_proxies must not be empty when server.client_ip_header is used",
            );
        }
        if header.is_empty() && !self.server.trusted_proxies.is_empty() {
            return invalid(
                "server.client_ip_header must not be empty when server.trusted_proxies is used",
            );
        }
        self.validate_access(is_on_port)?;

        if s.map_size_mib == 0 || s.map_size_mib > 16 * 1024 * 1024 {
            return invalid("storage.map_size_mib must be between 1 and 16777216");
        }
        if s.query_threads == 0 || s.query_threads > 256 {
            return invalid("storage.query_threads must be between 1 and 256");
        }
        let other_readers = match self.search.enabled {
            true => WRITER_READERS + INDEXER_READERS,
            false => WRITER_READERS,
        };
        let readers_in_use = self.worker_count() + s.query_threads + other_readers;
        if usize::try_from(s.max_readers).is_ok_and(|max| max < readers_in_use) {
            return Err(ConfigError::Invalid(format!(
                "storage.max_readers must be at least the number of workers plus storage.query_threads plus {other_readers} ({readers_in_use})"
            )));
        }
        self.validate_search()?;
        if s.reserved_size_mib > s.map_size_mib / 2 {
            return invalid(
                "storage.reserved_size_mib must be at most half of storage.map_size_mib",
            );
        }
        let max_write_budget =
            self.reserved_size() / (WRITE_ROUNDS_KEPT_FREE * BYTES_PER_WRITE_UNIT);
        if s.write_budget == 0 || s.write_budget > max_write_budget {
            return Err(ConfigError::Invalid(format!(
                "storage.write_budget must be between 1 and {max_write_budget} (the upper bound depends on the space reserved for cleanup)"
            )));
        }
        if s.commit_interval_ms > MAX_COMMIT_INTERVAL_MS {
            return Err(ConfigError::Invalid(format!(
                "storage.commit_interval_ms must be at most {MAX_COMMIT_INTERVAL_MS}"
            )));
        }
        if s.expiration_sweep_secs == 0 {
            return invalid("storage.expiration_sweep_secs must be at least 1");
        }
        if s.query_budget == 0 {
            return invalid("storage.query_budget must be at least 1");
        }
        if s.query_slice_bytes == 0 {
            return invalid("storage.query_slice_bytes must be at least 1");
        }
        if s.write_queue_bytes < l.max_message_bytes || s.write_queue_bytes > MAX_WRITE_QUEUE_BYTES
        {
            return Err(ConfigError::Invalid(format!(
                "storage.write_queue_bytes must be between limits.max_message_bytes and {MAX_WRITE_QUEUE_BYTES}"
            )));
        }

        let intervals = [
            ("storage.expiration_sweep_secs", s.expiration_sweep_secs),
            ("limits.handshake_timeout_secs", l.handshake_timeout_secs),
            ("limits.ping_interval_secs", l.ping_interval_secs),
            ("limits.idle_timeout_secs", l.idle_timeout_secs),
            ("limits.message_timeout_secs", l.message_timeout_secs),
            ("limits.send_buffer_grace_secs", l.send_buffer_grace_secs),
        ];
        if let Some((name, _)) = intervals.iter().find(|(_, secs)| *secs > MAX_INTERVAL_SECS) {
            return Err(ConfigError::Invalid(format!(
                "{name} must be at most {MAX_INTERVAL_SECS}"
            )));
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
            return Err(ConfigError::Invalid(format!(
                "limits.max_subscription_memory_mib must be between 1 and {MAX_SUBSCRIPTION_MEMORY_MIB}"
            )));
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
            return Err(ConfigError::Invalid(format!(
                "limits.allowed_kinds must have at most {MAX_ALLOWED_KINDS} entries"
            )));
        }
        if l.max_content_length_by_kind.len() > MAX_KINDS_WITH_OWN_CONTENT_LENGTH {
            return Err(ConfigError::Invalid(format!(
                "limits.max_content_length_by_kind must not have more than {MAX_KINDS_WITH_OWN_CONTENT_LENGTH} entries"
            )));
        }
        if l.min_pow_difficulty > ID_BITS {
            return Err(ConfigError::Invalid(format!(
                "limits.min_pow_difficulty must be at most {ID_BITS}"
            )));
        }
        let least_send_buffer = l
            .max_message_bytes
            .saturating_mul(LARGEST_MESSAGES_IN_SEND_BUFFER);
        if l.send_buffer_bytes < least_send_buffer {
            return Err(ConfigError::Invalid(format!(
                "limits.send_buffer_bytes must be at least {LARGEST_MESSAGES_IN_SEND_BUFFER} times limits.max_message_bytes ({least_send_buffer})"
            )));
        }
        if l.send_buffer_grace_secs == 0 {
            return invalid("limits.send_buffer_grace_secs must be at least 1");
        }
        let least_send_memory = l
            .send_buffer_bytes
            .saturating_mul(HOPELESS_MULTIPLE)
            .saturating_add(s.write_queue_bytes);
        if self.max_send_memory() < least_send_memory || l.max_send_memory_mib > MAX_SEND_MEMORY_MIB
        {
            return Err(ConfigError::Invalid(format!(
                "limits.max_send_memory_mib must be at least {HOPELESS_MULTIPLE} times limits.send_buffer_bytes plus storage.write_queue_bytes ({} MiB) and at most {MAX_SEND_MEMORY_MIB}",
                least_send_memory.div_ceil(MIB)
            )));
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

        let pubkey = &self.info.pubkey;
        let is_hex64 = pubkey.len() == 64
            && pubkey
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        if !pubkey.is_empty() && !is_hex64 {
            return invalid("info.pubkey must be empty or 64 lowercase hexadecimal digits");
        }
        self.validate_access_log()
    }

    fn validate_access_log(&self) -> Result<(), ConfigError> {
        let access_log = &self.access_log;
        if access_log.enabled && access_log.dir.as_os_str().is_empty() {
            return Err(ConfigError::Invalid(
                "access_log.dir must not be empty when access_log.enabled is true".to_owned(),
            ));
        }
        if access_log.keep_days > MAX_KEEP_DAYS {
            return Err(ConfigError::Invalid(format!(
                "access_log.keep_days must be at most {MAX_KEEP_DAYS}"
            )));
        }
        if access_log.max_file_size_mib > MAX_ACCESS_LOG_FILE_MIB {
            return Err(ConfigError::Invalid(format!(
                "access_log.max_file_size_mib must be at most {MAX_ACCESS_LOG_FILE_MIB}"
            )));
        }
        Ok(())
    }

    fn validate_access(&self, is_on_port: bool) -> Result<(), ConfigError> {
        let invalid = |message: &str| Err(ConfigError::Invalid(message.to_owned()));
        let access = &self.access;
        if !is_lowercase_header_name(&access.country_header) {
            return invalid(
                "access.country_header must be empty or a lowercase header name (letters, digits and -, at most 64 characters)",
            );
        }
        if is_on_port && access.uses_header() && self.server.trusted_proxies.is_empty() {
            return invalid(
                "server.trusted_proxies must not be empty when access.country_header is used",
            );
        }
        if access.restricts_countries() && !access.uses_header() && !access.uses_database() {
            return invalid(
                "access.country_header or access.geoip_database must not be empty when access.allowed_countries is used",
            );
        }
        Ok(())
    }

    fn validate_search(&self) -> Result<(), ConfigError> {
        let search = &self.search;
        let is_in_range = |value: usize, most: usize| (1..=most).contains(&value);
        if search.kinds.is_empty() {
            return Err(ConfigError::Invalid(
                "search.kinds must have at least one entry".to_owned(),
            ));
        }
        if !is_in_range(search.memory_mib, MAX_SEARCH_MEMORY_MIB) {
            return Err(ConfigError::Invalid(format!(
                "search.memory_mib must be between 1 and {MAX_SEARCH_MEMORY_MIB}"
            )));
        }
        if !is_in_range(search.max_query_bytes, MAX_SEARCH_QUERY_BYTES) {
            return Err(ConfigError::Invalid(format!(
                "search.max_query_bytes must be between 1 and {MAX_SEARCH_QUERY_BYTES}"
            )));
        }
        if search.max_candidates == 0 {
            return Err(ConfigError::Invalid(
                "search.max_candidates must be at least 1".to_owned(),
            ));
        }
        Ok(())
    }

    #[cfg(unix)]
    fn validate_socket_path(&self) -> Result<(), ConfigError> {
        if let ListenAddress::Unix(path) = &self.server.listen
            && let Err(error) = std::os::unix::net::SocketAddr::from_pathname(path)
        {
            return Err(ConfigError::Invalid(format!(
                "path in server.listen cannot be used for a Unix domain socket: {error}"
            )));
        }
        Ok(())
    }

    #[cfg(not(unix))]
    fn validate_socket_path(&self) -> Result<(), ConfigError> {
        match self.server.listen {
            ListenAddress::Tcp(_) => Ok(()),
            ListenAddress::Unix(_) => Err(ConfigError::Invalid(format!(
                "{UNIX_SOCKET_PREFIX} (Unix domain socket) in server.listen is only available on Unix-like systems"
            ))),
        }
    }

    pub fn warnings(&self) -> Vec<&'static str> {
        let server = &self.server;
        let is_only_for_this_machine = match &server.listen {
            ListenAddress::Tcp(address) => address.ip().to_canonical().is_loopback(),
            ListenAddress::Unix(_) => true,
        };
        let cannot_tell_clients_apart =
            is_only_for_this_machine && server.client_ip_header.is_empty();
        let counts_the_proxy_as_everyone = cannot_tell_clients_apart
            && (self.limits.max_connections_per_ip != 0
                || self.limits.max_filter_values_per_ip != 0);
        let access = &self.access;
        let has_sources = access.uses_header() || access.uses_database();
        [
            (
                counts_the_proxy_as_everyone,
                "listening on loopback or a Unix domain socket while server.client_ip_header is empty; behind a proxy or tunnel on the same machine, all clients count as one source, and limits.max_connections_per_ip and limits.max_filter_values_per_ip become limits for the whole relay",
            ),
            (
                has_sources && !access.restricts_countries(),
                "access.allowed_countries is empty, so there is no country restriction; access.country_header and access.geoip_database are not used",
            ),
            (
                access.restricts_countries() && access.uses_database() && cannot_tell_clients_apart,
                "listening on loopback or a Unix domain socket while server.client_ip_header is empty; behind a proxy or tunnel on the same machine, access.geoip_database is looked up with the address of the proxy, and the country of every client is unknown",
            ),
            (
                self.access_log.enabled && cannot_tell_clients_apart,
                "listening on loopback or a Unix domain socket while server.client_ip_header is empty; behind a proxy or tunnel on the same machine, the access log has the address of the proxy instead of the addresses of the clients",
            ),
        ]
        .into_iter()
        .filter_map(|(applies, warning)| applies.then_some(warning))
        .collect()
    }

    pub fn max_send_memory(&self) -> usize {
        self.limits.max_send_memory_mib.saturating_mul(MIB)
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

    pub fn map_size(&self) -> usize {
        self.storage.map_size_mib.saturating_mul(MIB)
    }

    pub fn reserved_size(&self) -> usize {
        match self.storage.reserved_size_mib {
            0 => StoreOptions::new(self.map_size()).reserved_size,
            mib => mib.saturating_mul(MIB),
        }
    }

    pub fn max_subscription_memory(&self) -> usize {
        self.limits.max_subscription_memory_mib.saturating_mul(MIB)
    }

    pub fn worker_count(&self) -> usize {
        match self.server.workers {
            0 => std::thread::available_parallelism().map_or(1, usize::from),
            n => n,
        }
    }
}

fn is_lowercase_header_name(name: &str) -> bool {
    name.len() <= MAX_HEADER_NAME_BYTES
        && name
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = include_str!("../../../config/relay.example.toml");

    #[test]
    fn 設定サンプルファイルは既定値と一致する() {
        let example = Config::from_toml(EXAMPLE).expect("設定サンプルファイルを読める");
        assert_eq!(example, Config::default());
    }

    #[test]
    fn 設定サンプルファイルは全項目を網羅している() {
        let table: toml::Table = EXAMPLE.parse().expect("設定サンプルファイルを読める");
        let count = |name: &str| table[name].as_table().map_or(0, |t| t.len());
        assert_eq!(count("server"), 6);
        assert_eq!(count("access"), 4);
        assert_eq!(count("storage"), 14);
        assert_eq!(count("limits"), 33);
        assert_eq!(count("search"), 6);
        assert_eq!(count("info"), 8);
        assert_eq!(count("web"), 2);
        assert_eq!(count("log"), 1);
        assert_eq!(count("access_log"), 5);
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
    fn 値の組み合わせを確認する() {
        let bad = [
            "[limits]\nmax_subid_length = 65\n",
            "[limits]\nmax_limit = 10\ndefault_limit = 11\n",
            "[limits]\nping_interval_secs = 60\nidle_timeout_secs = 60\n",
            "[limits]\nevent_rate_per_sec = 0\n",
            "[limits]\nmin_pow_difficulty = 257\n",
            "[limits]\nsend_buffer_bytes = 1024\n",
            "[limits]\nsend_buffer_bytes = 524287\n",
            "[limits]\nsend_buffer_grace_secs = 0\n",
            "[limits]\nmax_send_memory_mib = 23\n",
            "[limits]\nmax_send_memory_mib = 1048577\n",
            "[server]\ntrusted_proxies = [\"127.0.0.1\"]\n",
            "[storage]\nmap_size_mib = 0\n",
            "[storage]\nquery_threads = 0\n",
            "[server]\nworkers = 4\n[storage]\nquery_threads = 2\nmax_readers = 6\n",
            "[storage]\nquery_slice_bytes = 0\n",
            "[storage]\nwrite_budget = 0\n",
            "[storage]\nwrite_budget = 8193\n",
            "[storage]\ncommit_interval_ms = 1001\n",
            "[storage]\nmap_size_mib = 64\n",
            "[storage]\nreserved_size_mib = 32\n",
            "[storage]\nreserved_size_mib = 513\n",
            "[storage]\nquery_budget = 0\n",
            "[limits]\nmax_subscription_memory_mib = 0\n",
            "[storage]\nwrite_queue_bytes = 131071\n",
            "[limits]\nmessage_timeout_secs = 0\n",
            "[limits]\nidle_timeout_secs = 9223372036854775807\n",
            "[limits]\nmax_filter_values_per_request = 1999\n",
            "[limits]\nmax_filter_values_per_connection = 4999\n",
            "[limits]\nmax_filter_values_per_ip = 19999\n",
            "[server]\nclient_ip_header = \"x-real-ip\"\n",
            "[server]\nclient_ip_header = \"X-Real-IP\"\ntrusted_proxies = [\"127.0.0.1\"]\n",
            "[server]\nclient_ip_header = \"x real ip\"\ntrusted_proxies = [\"127.0.0.1\"]\n",
            "[info]\npubkey = \"ABC\"\n",
            "[access]\nallowed_countries = [\"JP\"]\n",
            "[access]\nallowed_countries = [\"JP\"]\nunknown_country = \"allow\"\n",
            "[access]\nallowed_countries = [\"JP\"]\ncountry_header = \"x-country\"\n",
            "[access]\ncountry_header = \"x-country\"\n",
            "[server]\nclient_ip_header = \"x-real-ip\"\ntrusted_proxies = [\"127.0.0.1\"]\n[access]\ncountry_header = \"X-Country\"\n",
            "[search]\nkinds = []\n",
            "[search]\nmemory_mib = 0\n",
            "[search]\nmemory_mib = 1025\n",
            "[search]\nmax_query_bytes = 0\n",
            "[search]\nmax_query_bytes = 4097\n",
            "[search]\nmax_candidates = 0\n",
            "[server]\nworkers = 4\n[storage]\nquery_threads = 2\nmax_readers = 7\n[search]\nenabled = true\n",
            "[access_log]\nenabled = true\n",
            "[access_log]\nenabled = true\ndir = \"\"\nkeep_days = 7\n",
            "[access_log]\nkeep_days = 36501\n",
            "[access_log]\nmax_file_size_mib = 16777217\n",
        ];
        for text in bad {
            assert!(
                matches!(Config::from_toml(text), Err(ConfigError::Invalid(_))),
                "エラーになるはず: {text:?}"
            );
        }

        let good = [
            "[limits]\nevent_rate_per_sec = 0\nevent_burst = 0\n",
            "[limits]\nsend_buffer_bytes = 524288\n",
            "[limits]\nmax_filter_values_per_ip = 0\n",
            "[limits]\nmax_filter_values_per_ip = 20000\n",
            "[limits]\nmax_send_memory_mib = 24\n",
            "[server]\nclient_ip_header = \"x-real-ip\"\ntrusted_proxies = [\"127.0.0.1\", \"::1\"]\n",
            "[server]\nclient_ip_header = \"cf-connecting-ip\"\ntrusted_proxies = [\"127.0.0.1\"]\n",
            "[storage]\ndurability = \"no-meta-sync\"\n",
            "[storage]\ncommit_interval_ms = 0\n",
            "[storage]\ncommit_interval_ms = 1000\n",
            "[server]\nworkers = 4\n[storage]\nquery_threads = 2\nmax_readers = 7\n",
            "[log]\nlevel = \"debug\"\n",
            "[server]\nclient_ip_header = \"x-real-ip\"\ntrusted_proxies = [\"127.0.0.1\"]\n[access]\nallowed_countries = [\"JP\"]\ncountry_header = \"x-country\"\n",
            "[access]\nallowed_countries = [\"JP\", \"US\"]\ngeoip_database = \"country.mmdb\"\nunknown_country = \"allow\"\n",
            "[access]\ngeoip_database = \"country.mmdb\"\n",
            "[search]\nmemory_mib = 1\nmax_query_bytes = 4096\nkinds = [1]\n",
            "[server]\nworkers = 4\n[storage]\nquery_threads = 2\nmax_readers = 8\n[search]\nenabled = true\n",
            "[access_log]\nenabled = true\ndir = \"log\"\n",
            "[access_log]\nkeep_days = 36500\nqueries = true\n",
            "[access_log]\nmax_file_size_mib = 0\n",
            "[access_log]\nmax_file_size_mib = 16777216\n",
        ];
        for text in good {
            Config::from_toml(text).unwrap_or_else(|e| panic!("読めるはず: {text:?}: {e}"));
        }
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

    #[test]
    fn リバースプロキシ配下で全員が同一接続元になり得る設定に警告を出す() {
        let warned = |text: &str| {
            let config = Config::from_toml(text).unwrap_or_else(|e| panic!("{text:?}: {e}"));
            !config.warnings().is_empty()
        };
        assert!(warned(""));
        assert!(warned("[server]\nlisten = \"[::1]:7777\"\n"));
        assert!(warned("[server]\nlisten = \"[::ffff:127.0.0.1]:7777\"\n"));
        assert!(!warned("[server]\nlisten = \"0.0.0.0:7777\"\n"));
        assert!(warned("[limits]\nmax_connections_per_ip = 0\n"));
        assert!(warned("[limits]\nmax_filter_values_per_ip = 0\n"));
        assert!(!warned(
            "[limits]\nmax_connections_per_ip = 0\nmax_filter_values_per_ip = 0\n"
        ));
        assert!(!warned(
            "[server]\nclient_ip_header = \"x-real-ip\"\ntrusted_proxies = [\"127.0.0.1\"]\n"
        ));
    }

    #[test]
    fn 国コードは大文字_2_文字のみ受理する() {
        let read = |countries: &str| {
            Config::from_toml(&format!(
                "[access]\ngeoip_database = \"country.mmdb\"\nallowed_countries = {countries}\n"
            ))
        };
        let config = read("[\"JP\", \"US\"]").unwrap();
        let codes: Vec<_> = config
            .access
            .allowed_countries
            .iter()
            .map(CountryCode::to_string)
            .collect();
        assert_eq!(codes, ["JP", "US"]);
        assert_eq!(config.access.unknown_country, UnknownCountry::Deny);
        for bad in [
            "[\"jp\"]",
            "[\"JPN\"]",
            "[\"\"]",
            "[\"T1\"]",
            "[\"XX\"]",
            "[\"JP\", \"日本\"]",
            "\"JP\"",
        ] {
            assert!(matches!(read(bad), Err(ConfigError::Parse(_))), "{bad}");
        }
        assert!(matches!(
            Config::from_toml("[access]\nunknown_country = \"refuse\"\n"),
            Err(ConfigError::Parse(_))
        ));
    }

    #[test]
    fn 国別制限が機能しない設定に警告を出す() {
        let warnings = |text: &str| {
            let config = Config::from_toml(text).unwrap_or_else(|e| panic!("{text:?}: {e}"));
            config.warnings()
        };
        let everywhere = "[server]\nlisten = \"0.0.0.0:7777\"\n";
        let behind_proxy =
            "[server]\nclient_ip_header = \"x-real-ip\"\ntrusted_proxies = [\"127.0.0.1\"]\n";
        let database = "[access]\ngeoip_database = \"country.mmdb\"\n";
        let only_japan = "allowed_countries = [\"JP\"]\n";

        for server in [everywhere, behind_proxy] {
            let without_countries = warnings(&format!("{server}{database}"));
            assert_eq!(without_countries.len(), 1);
            assert!(without_countries[0].contains("access.allowed_countries"));
            assert!(warnings(&format!("{server}{database}{only_japan}")).is_empty());
        }
        let on_loopback = warnings(&format!("{database}{only_japan}"));
        assert_eq!(on_loopback.len(), 2);
        assert!(on_loopback[1].contains("access.geoip_database"));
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

    #[test]
    fn 待ち受けるアドレスは_ログに出した形のまま読み直せる() {
        let parse = |text: &str| ListenAddress::try_from(text.to_owned());
        for text in [
            "127.0.0.1:7777",
            "[::1]:0",
            "unix:/run/relay.sock",
            "unix:relay.sock",
        ] {
            assert_eq!(parse(text).unwrap().to_string(), text);
        }
        assert_eq!(
            parse("unix:/run/relay.sock"),
            Ok(ListenAddress::Unix(PathBuf::from("/run/relay.sock")))
        );
        for text in [
            "",
            "unix:",
            "/run/relay.sock",
            "127.0.0.1",
            "relay.example:80",
        ] {
            assert!(parse(text).is_err(), "{text:?}");
        }
    }

    #[test]
    fn ソケット権限は所有者がアクセス可能な_3_桁の_8_進数のみ受理する() {
        let parse = |text: &str| SocketMode::try_from(text.to_owned()).map(SocketMode::bits);
        assert_eq!(parse("660"), Ok(0o660));
        assert_eq!(parse("600"), Ok(0o600));
        assert_eq!(parse("777"), Ok(0o777));
        for text in ["", "66", "0660", "4660", "680", "+66", "060", "466", "rw-"] {
            assert!(parse(text).is_err(), "{text:?}");
        }
        assert!(matches!(
            Config::from_toml("[server]\nunix_socket_mode = 660\n"),
            Err(ConfigError::Parse(_))
        ));
    }

    #[cfg(not(unix))]
    #[test]
    fn unix_ドメインソケットは非対応_os_では設定エラーになる() {
        let error = Config::from_toml("[server]\nlisten = \"unix:relay.sock\"\n").unwrap_err();
        assert!(matches!(error, ConfigError::Invalid(_)));
        assert!(error.to_string().contains("Unix-like systems"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn unix_ドメインソケットでは信頼するリバースプロキシのアドレスを不要とし_ヘッダー未設定時に警告を出す()
     {
        let read = |more: &str| {
            Config::from_toml(&format!("[server]\nlisten = \"unix:relay.sock\"\n{more}"))
        };
        assert_eq!(read("").unwrap().warnings().len(), 1);
        let header = "client_ip_header = \"x-real-ip\"\n";
        assert!(read(header).unwrap().warnings().is_empty());
        let proxies = "trusted_proxies = [\"127.0.0.1\"]\n";
        read(&format!("{header}{proxies}")).unwrap();
        assert!(matches!(read(proxies), Err(ConfigError::Invalid(_))));
        read("[access]\nallowed_countries = [\"JP\"]\ncountry_header = \"x-country\"\n").unwrap();

        let too_long = format!("[server]\nlisten = \"unix:/{}\"\n", "x".repeat(200));
        for text in [
            too_long.as_str(),
            "[server]\nlisten = \"unix:\\u0000abc\"\n",
        ] {
            assert!(
                matches!(Config::from_toml(text), Err(ConfigError::Invalid(_))),
                "{text:?}"
            );
        }
    }

    #[test]
    fn 検索インデックスの保存先が空ならデータディレクトリ配下になる() {
        let mut config = Config::default();
        config.storage.path = PathBuf::from("data/other");
        assert_eq!(config.search_path(), Path::new("data/other/search"));
        config.search.path = PathBuf::from("data/index");
        assert_eq!(config.search_path(), Path::new("data/index"));
    }

    #[test]
    fn ワーカーの数は_0_ならコアの数() {
        let mut config = Config::default();
        assert!(config.worker_count() >= 1);
        config.server.workers = 3;
        assert_eq!(config.worker_count(), 3);
    }
}
