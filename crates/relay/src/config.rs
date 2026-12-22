use std::fmt::{self, Display, Formatter};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};

use sabotenic_store::StoreOptions;
use serde::Deserialize;

use crate::backlog::HOPELESS_MULTIPLE;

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
const OWNER_CAN_CONNECT: u32 = 0o600;

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub server: Server,
    pub storage: Storage,
    pub limits: Limits,
    pub info: Info,
    pub log: Log,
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
            Some("") => Err(format!("{UNIX_SOCKET_PREFIX} のあとに、ソケットのパスを書く")),
            Some(path) => Ok(Self::Unix(PathBuf::from(path))),
            None => text.parse().map(Self::Tcp).map_err(|_| {
                format!(
                    "待ち受けるアドレスは、アドレス:ポートか {UNIX_SOCKET_PREFIX}<パス> の形にする: {text:?}"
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
                    "ソケットのアクセス権は 3 桁の 8 進数にし、持ち主の読み書き（最初の桁の 6）を含める: {text:?}"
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
    pub min_pow_difficulty: u32,
    pub send_buffer_bytes: usize,
    pub send_buffer_grace_secs: u64,
    pub max_send_memory_mib: usize,
    pub event_rate_per_sec: u32,
    pub event_burst: u32,
    pub req_rate_per_sec: u32,
    pub req_burst: u32,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Info {
    pub name: String,
    pub description: String,
    pub pubkey: String,
    pub contact: String,
    pub icon: String,
    pub banner: String,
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

impl Default for Info {
    fn default() -> Self {
        Self {
            name: "sabotenic-relay".to_owned(),
            description: String::new(),
            pubkey: String::new(),
            contact: String::new(),
            icon: String::new(),
            banner: String::new(),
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
    #[error("設定のファイルを読めない（{path}）: {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("設定の書式が正しくない: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("設定の値が正しくない: {0}")]
    Invalid(String),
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

    pub fn validate(&self) -> Result<(), ConfigError> {
        let invalid = |message: &str| Err(ConfigError::Invalid(message.to_owned()));
        let s = &self.storage;
        let l = &self.limits;

        if self.server.workers > 1024 {
            return invalid("server.workers は 1024 以下にする");
        }
        self.validate_socket_path()?;
        let header = &self.server.client_ip_header;
        if header.len() > 64
            || !header
                .bytes()
                .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
        {
            return invalid(
                "server.client_ip_header は空か、小文字のヘッダーの名前（英数字と - で 64 文字以下）にする",
            );
        }
        let is_on_port = matches!(self.server.listen, ListenAddress::Tcp(_));
        if is_on_port && !header.is_empty() && self.server.trusted_proxies.is_empty() {
            return invalid(
                "server.client_ip_header を使うときは server.trusted_proxies を空にしない",
            );
        }
        if header.is_empty() && !self.server.trusted_proxies.is_empty() {
            return invalid(
                "server.trusted_proxies を使うときは server.client_ip_header を空にしない",
            );
        }

        if s.map_size_mib == 0 || s.map_size_mib > 16 * 1024 * 1024 {
            return invalid("storage.map_size_mib は 1 以上 16777216 以下にする");
        }
        if s.query_threads == 0 || s.query_threads > 256 {
            return invalid("storage.query_threads は 1 以上 256 以下にする");
        }
        let readers_in_use = self.worker_count() + s.query_threads + WRITER_READERS;
        if usize::try_from(s.max_readers).is_ok_and(|max| max < readers_in_use) {
            return Err(ConfigError::Invalid(format!(
                "storage.max_readers は、ワーカーの数と storage.query_threads の合計に {WRITER_READERS} を足した数（{readers_in_use}）以上にする"
            )));
        }
        if s.reserved_size_mib > s.map_size_mib / 2 {
            return invalid("storage.reserved_size_mib は storage.map_size_mib の半分以下にする");
        }
        let max_write_budget =
            self.reserved_size() / (WRITE_ROUNDS_KEPT_FREE * BYTES_PER_WRITE_UNIT);
        if s.write_budget == 0 || s.write_budget > max_write_budget {
            return Err(ConfigError::Invalid(format!(
                "storage.write_budget は 1 以上 {max_write_budget} 以下にする（上限は、片付けのために空けておく大きさで決まる）"
            )));
        }
        if s.commit_interval_ms > MAX_COMMIT_INTERVAL_MS {
            return Err(ConfigError::Invalid(format!(
                "storage.commit_interval_ms は {MAX_COMMIT_INTERVAL_MS} 以下にする"
            )));
        }
        if s.expiration_sweep_secs == 0 {
            return invalid("storage.expiration_sweep_secs は 1 以上にする");
        }
        if s.query_budget == 0 {
            return invalid("storage.query_budget は 1 以上にする");
        }
        if s.query_slice_bytes == 0 {
            return invalid("storage.query_slice_bytes は 1 以上にする");
        }
        if s.write_queue_bytes < l.max_message_bytes || s.write_queue_bytes > MAX_WRITE_QUEUE_BYTES
        {
            return Err(ConfigError::Invalid(format!(
                "storage.write_queue_bytes は limits.max_message_bytes 以上 {MAX_WRITE_QUEUE_BYTES} 以下にする"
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
                "{name} は {MAX_INTERVAL_SECS} 以下にする"
            )));
        }

        if l.max_connections == 0 {
            return invalid("limits.max_connections は 1 以上にする");
        }
        if l.handshake_timeout_secs == 0 {
            return invalid("limits.handshake_timeout_secs は 1 以上にする");
        }
        if l.ping_interval_secs == 0 || l.idle_timeout_secs <= l.ping_interval_secs {
            return invalid(
                "limits.ping_interval_secs は 1 以上、limits.idle_timeout_secs はそれより大きくする",
            );
        }
        if l.message_timeout_secs == 0 {
            return invalid("limits.message_timeout_secs は 1 以上にする");
        }
        if l.max_http_head_bytes < 512 {
            return invalid("limits.max_http_head_bytes は 512 以上にする");
        }
        if l.max_message_bytes < 1024 {
            return invalid("limits.max_message_bytes は 1024 以上にする");
        }
        if l.max_subscriptions == 0 || l.max_filters == 0 || l.max_filter_values == 0 {
            return invalid(
                "limits の max_subscriptions、max_filters、max_filter_values は 1 以上にする",
            );
        }
        if l.max_filter_values_per_request < l.max_filter_values
            || l.max_filter_values_per_connection < l.max_filter_values_per_request
        {
            return invalid(
                "limits の max_filter_values、max_filter_values_per_request、max_filter_values_per_connection は、この順に大きくするか、同じにする",
            );
        }
        if l.max_filter_values_per_ip != 0
            && l.max_filter_values_per_ip < l.max_filter_values_per_connection
        {
            return invalid(
                "limits.max_filter_values_per_ip は 0 か、limits.max_filter_values_per_connection 以上にする",
            );
        }
        if l.max_subscription_memory_mib == 0
            || l.max_subscription_memory_mib > MAX_SUBSCRIPTION_MEMORY_MIB
        {
            return Err(ConfigError::Invalid(format!(
                "limits.max_subscription_memory_mib は 1 以上 {MAX_SUBSCRIPTION_MEMORY_MIB} 以下にする"
            )));
        }
        if l.max_subid_length == 0 || l.max_subid_length > 64 {
            return invalid("limits.max_subid_length は 1 以上 64 以下にする（NIP-01）");
        }
        if l.max_limit == 0 || l.default_limit == 0 || l.default_limit > l.max_limit {
            return invalid(
                "limits.max_limit は 1 以上、limits.default_limit は 1 以上 max_limit 以下にする",
            );
        }
        if l.min_pow_difficulty > ID_BITS {
            return Err(ConfigError::Invalid(format!(
                "limits.min_pow_difficulty は {ID_BITS} 以下にする"
            )));
        }
        let least_send_buffer = l
            .max_message_bytes
            .saturating_mul(LARGEST_MESSAGES_IN_SEND_BUFFER);
        if l.send_buffer_bytes < least_send_buffer {
            return Err(ConfigError::Invalid(format!(
                "limits.send_buffer_bytes は limits.max_message_bytes の {LARGEST_MESSAGES_IN_SEND_BUFFER} 倍（{least_send_buffer}）以上にする"
            )));
        }
        if l.send_buffer_grace_secs == 0 {
            return invalid("limits.send_buffer_grace_secs は 1 以上にする");
        }
        let least_send_memory = l
            .send_buffer_bytes
            .saturating_mul(HOPELESS_MULTIPLE)
            .saturating_add(s.write_queue_bytes);
        if self.max_send_memory() < least_send_memory || l.max_send_memory_mib > MAX_SEND_MEMORY_MIB
        {
            return Err(ConfigError::Invalid(format!(
                "limits.max_send_memory_mib は、limits.send_buffer_bytes の {HOPELESS_MULTIPLE} 倍と storage.write_queue_bytes の合計（{} MiB）以上 {MAX_SEND_MEMORY_MIB} 以下にする",
                least_send_memory.div_ceil(MIB)
            )));
        }
        if (l.event_rate_per_sec == 0) != (l.event_burst == 0) {
            return invalid(
                "limits.event_rate_per_sec と limits.event_burst は、両方 0 か、両方 1 以上にする",
            );
        }
        if (l.req_rate_per_sec == 0) != (l.req_burst == 0) {
            return invalid(
                "limits.req_rate_per_sec と limits.req_burst は、両方 0 か、両方 1 以上にする",
            );
        }

        let pubkey = &self.info.pubkey;
        let is_hex64 = pubkey.len() == 64
            && pubkey
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        if !pubkey.is_empty() && !is_hex64 {
            return invalid("info.pubkey は空か、64 文字の小文字の 16 進数にする");
        }
        Ok(())
    }

    #[cfg(unix)]
    fn validate_socket_path(&self) -> Result<(), ConfigError> {
        if let ListenAddress::Unix(path) = &self.server.listen
            && let Err(error) = std::os::unix::net::SocketAddr::from_pathname(path)
        {
            return Err(ConfigError::Invalid(format!(
                "server.listen のパスは、Unix ドメインソケットに使えない: {error}"
            )));
        }
        Ok(())
    }

    #[cfg(not(unix))]
    fn validate_socket_path(&self) -> Result<(), ConfigError> {
        match self.server.listen {
            ListenAddress::Tcp(_) => Ok(()),
            ListenAddress::Unix(_) => Err(ConfigError::Invalid(format!(
                "server.listen の {UNIX_SOCKET_PREFIX}（Unix ドメインソケット）は、Unix 系の OS でだけ使える"
            ))),
        }
    }

    pub fn warnings(&self) -> Vec<&'static str> {
        let server = &self.server;
        let is_only_for_this_machine = match &server.listen {
            ListenAddress::Tcp(address) => address.ip().to_canonical().is_loopback(),
            ListenAddress::Unix(_) => true,
        };
        let counts_the_proxy_as_everyone = is_only_for_this_machine
            && server.client_ip_header.is_empty()
            && (self.limits.max_connections_per_ip != 0
                || self.limits.max_filter_values_per_ip != 0);
        counts_the_proxy_as_everyone
            .then_some(
                "ループバックか Unix ドメインソケットで待ち受けていて、server.client_ip_header が空になっている。同じ機械のプロキシやトンネルを通すと、全員が 1 つの接続元として数えられ、limits の max_connections_per_ip と max_filter_values_per_ip が全体の上限になる",
            )
            .into_iter()
            .collect()
    }

    pub fn max_send_memory(&self) -> usize {
        self.limits.max_send_memory_mib.saturating_mul(MIB)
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

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = include_str!("../../../config/relay.example.toml");

    #[test]
    fn 見本のファイルは既定値と一致する() {
        let example = Config::from_toml(EXAMPLE).expect("見本のファイルを読める");
        assert_eq!(example, Config::default());
    }

    #[test]
    fn 見本のファイルは全部の項目を並べている() {
        let table: toml::Table = EXAMPLE.parse().expect("見本のファイルを読める");
        let count = |name: &str| table[name].as_table().map_or(0, |t| t.len());
        assert_eq!(count("server"), 6);
        assert_eq!(count("storage"), 14);
        assert_eq!(count("limits"), 29);
        assert_eq!(count("info"), 6);
        assert_eq!(count("log"), 1);
    }

    #[test]
    fn 空の設定は既定値になる() {
        assert_eq!(
            Config::from_toml("").expect("空でも読める"),
            Config::default()
        );
    }

    #[test]
    fn 既定値は確認を通る() {
        Config::default().validate().expect("既定値は正しい");
    }

    #[test]
    fn 知らない項目はエラーになる() {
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
        ];
        for text in good {
            Config::from_toml(text).unwrap_or_else(|e| panic!("読めるはず: {text:?}: {e}"));
        }
    }

    #[test]
    fn 前段の後ろで全員が同じ接続元になりうる設定に注意する() {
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
    fn ソケットのアクセス権は_持ち主が使える_3_桁の_8_進数だけを受ける() {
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
    fn unix_ドメインソケットは_使えない_os_では設定の誤りになる() {
        let error = Config::from_toml("[server]\nlisten = \"unix:relay.sock\"\n").unwrap_err();
        assert!(matches!(error, ConfigError::Invalid(_)));
        assert!(error.to_string().contains("Unix 系の OS"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn unix_ドメインソケットでは_信用する前段のアドレスが要らず_ヘッダーが空なら注意する() {
        let read = |more: &str| {
            Config::from_toml(&format!("[server]\nlisten = \"unix:relay.sock\"\n{more}"))
        };
        assert_eq!(read("").unwrap().warnings().len(), 1);
        let header = "client_ip_header = \"x-real-ip\"\n";
        assert!(read(header).unwrap().warnings().is_empty());
        let proxies = "trusted_proxies = [\"127.0.0.1\"]\n";
        read(&format!("{header}{proxies}")).unwrap();
        assert!(matches!(read(proxies), Err(ConfigError::Invalid(_))));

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
    fn ワーカーの数は_0_ならコアの数() {
        let mut config = Config::default();
        assert!(config.worker_count() >= 1);
        config.server.workers = 3;
        assert_eq!(config.worker_count(), 3);
    }
}
