use std::fmt::{self, Display, Formatter};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::public_url::{PublicUrl, optional_public_url};
use super::{Config, ConfigError, invalid};
use crate::relay_key::is_open_to_others;

const MAX_WORKERS: usize = 1024;
const MAX_HEADER_NAME_BYTES: usize = 64;
const UNIX_SOCKET_PREFIX: &str = "unix:";
const OWNER_CAN_CONNECT: u32 = 0o600;
const SECRET_KEY_DIGITS: usize = 64;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Server {
    pub listen: ListenAddress,
    pub unix_socket_mode: SocketMode,
    #[serde(deserialize_with = "optional_public_url")]
    pub public_url: Option<PublicUrl>,
    pub workers: usize,
    pub pin_workers: bool,
    pub client_ip_header: String,
    pub trusted_proxies: Vec<IpAddr>,
    pub secret_key_file: PathBuf,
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

impl Default for Server {
    fn default() -> Self {
        Self {
            listen: SocketAddr::from(([127, 0, 0, 1], 7777)).into(),
            unix_socket_mode: SocketMode::OWNER_AND_GROUP,
            public_url: None,
            workers: 0,
            pin_workers: false,
            client_ip_header: String::new(),
            trusted_proxies: Vec::new(),
            secret_key_file: PathBuf::new(),
        }
    }
}

impl Config {
    pub(super) fn validate_server(&self) -> Result<(), ConfigError> {
        let server = &self.server;
        if server.workers > MAX_WORKERS {
            return invalid(format!("server.workers must be at most {MAX_WORKERS}"));
        }
        self.validate_socket_path()?;
        if has_only_key_digits(&server.secret_key_file) {
            return invalid(
                "server.secret_key_file must be the path of a file with the secret key, not the key itself; if this was the real key, make a new one",
            );
        }
        let header = &server.client_ip_header;
        if !is_lowercase_header_name(header) {
            return invalid(
                "server.client_ip_header must be empty or a lowercase header name (letters, digits and -, at most 64 characters)",
            );
        }
        if self.listens_on_port() && !header.is_empty() && server.trusted_proxies.is_empty() {
            return invalid(
                "server.trusted_proxies must not be empty when server.client_ip_header is used",
            );
        }
        if header.is_empty() && !server.trusted_proxies.is_empty() {
            return invalid(
                "server.client_ip_header must not be empty when server.trusted_proxies is used",
            );
        }
        Ok(())
    }

    #[cfg(unix)]
    fn validate_socket_path(&self) -> Result<(), ConfigError> {
        if let ListenAddress::Unix(path) = &self.server.listen
            && let Err(error) = std::os::unix::net::SocketAddr::from_pathname(path)
        {
            return invalid(format!(
                "path in server.listen cannot be used for a Unix domain socket: {error}"
            ));
        }
        Ok(())
    }

    #[cfg(not(unix))]
    fn validate_socket_path(&self) -> Result<(), ConfigError> {
        match self.server.listen {
            ListenAddress::Tcp(_) => Ok(()),
            ListenAddress::Unix(_) => invalid(format!(
                "{UNIX_SOCKET_PREFIX} (Unix domain socket) in server.listen is only available on Unix-like systems"
            )),
        }
    }

    pub(super) fn listens_on_port(&self) -> bool {
        matches!(self.server.listen, ListenAddress::Tcp(_))
    }

    pub(super) fn cannot_tell_clients_apart(&self) -> bool {
        let is_only_for_this_machine = match &self.server.listen {
            ListenAddress::Tcp(address) => address.ip().to_canonical().is_loopback(),
            ListenAddress::Unix(_) => true,
        };
        is_only_for_this_machine && self.server.client_ip_header.is_empty()
    }

    pub(super) fn server_warnings(&self) -> Vec<&'static str> {
        let limits = &self.limits;
        let counts_the_proxy_as_everyone = self.cannot_tell_clients_apart()
            && (limits.max_connections_per_ip != 0
                || limits.max_filter_values_per_ip != 0
                || limits.max_subscription_memory_percent_per_ip != 0
                || limits.write_cost_per_sec_per_ip != 0
                || limits.max_stored_mib_per_day_per_ip != 0);
        let counts_the_proxy_as_everyone = counts_the_proxy_as_everyone.then_some(
            "listening on loopback or a Unix domain socket while server.client_ip_header is empty; behind a proxy or tunnel on the same machine, all clients count as one source, and the limits per source in [limits] (the keys with per_ip in their names) become limits for the whole relay",
        );
        let others_can_use_the_key = is_open_to_others(&self.server.secret_key_file).then_some(
            "other users can read or change the file in server.secret_key_file; let only its owner read it (chmod 600)",
        );
        [counts_the_proxy_as_everyone, others_can_use_the_key]
            .into_iter()
            .flatten()
            .collect()
    }

    pub fn worker_count(&self) -> usize {
        match self.server.workers {
            0 => std::thread::available_parallelism().map_or(1, usize::from),
            n => n,
        }
    }
}

fn has_only_key_digits(path: &Path) -> bool {
    path.to_str().is_some_and(|text| {
        text.len() == SECRET_KEY_DIGITS && text.bytes().all(|b| b.is_ascii_hexdigit())
    })
}

pub(super) fn is_lowercase_header_name(name: &str) -> bool {
    name.len() <= MAX_HEADER_NAME_BYTES
        && name
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::tests::{assert_invalid, assert_valid};

    #[test]
    fn 待ち受けとリバースプロキシの設定の組み合わせを確認する() {
        assert_invalid(&[
            "[server]\ntrusted_proxies = [\"127.0.0.1\"]\n",
            "[server]\nclient_ip_header = \"x-real-ip\"\n",
            "[server]\nclient_ip_header = \"X-Real-IP\"\ntrusted_proxies = [\"127.0.0.1\"]\n",
            "[server]\nclient_ip_header = \"x real ip\"\ntrusted_proxies = [\"127.0.0.1\"]\n",
        ]);
        assert_valid(&[
            "[server]\nclient_ip_header = \"x-real-ip\"\ntrusted_proxies = [\"127.0.0.1\", \"::1\"]\n",
            "[server]\nclient_ip_header = \"cf-connecting-ip\"\ntrusted_proxies = [\"127.0.0.1\"]\n",
        ]);
    }

    #[test]
    fn 公開_url_は空なら未設定とし_形式が違えばエラーにする() {
        let read = |url: &str| Config::from_toml(&format!("[server]\npublic_url = {url:?}\n"));
        assert_eq!(read("").unwrap().server.public_url, None);
        let config = read("wss://relay.example/").unwrap();
        let url = config.server.public_url.unwrap();
        assert!(url.matches("https://relay.example"));
        for bad in [
            "relay.example",
            "https://relay.example/",
            "wss://relay.example/?a",
        ] {
            let error = read(bad).unwrap_err();
            assert!(matches!(error, ConfigError::Parse(_)), "{bad}");
            assert!(error.to_string().contains("public URL must be"), "{error}");
        }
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
        let unlimited = [
            "max_connections_per_ip = 0\n",
            "max_filter_values_per_ip = 0\n",
            "max_subscription_memory_percent_per_ip = 0\n",
            "write_cost_per_sec_per_ip = 0\nwrite_cost_burst_per_ip = 0\n",
            "max_stored_mib_per_day_per_ip = 0\n",
        ];
        for limited in 0..unlimited.len() {
            let mut others = unlimited.to_vec();
            others.remove(limited);
            assert!(warned(&format!("[limits]\n{}", others.concat())));
        }
        assert!(!warned(&format!("[limits]\n{}", unlimited.concat())));
        assert!(!warned(
            "[server]\nclient_ip_header = \"x-real-ip\"\ntrusted_proxies = [\"127.0.0.1\"]\n"
        ));
    }

    #[test]
    fn 鍵のファイルのパスに鍵そのものを書くと_値を示さずにエラーにする() {
        for key in ["0b".repeat(32), "0B".repeat(32)] {
            let text = format!("[server]\nsecret_key_file = \"{key}\"\n");
            let error = Config::from_toml(&text).unwrap_err();
            assert!(matches!(error, ConfigError::Invalid(_)), "{error}");
            assert!(!format!("{error} {error:?}").contains(&key[..4]), "{error}");
        }
        assert_valid(&["[server]\nsecret_key_file = \"relay.key\"\n"]);
    }

    #[cfg(unix)]
    #[test]
    fn 鍵のファイルをほかの利用者が読めるときだけ警告する() {
        use std::os::unix::fs::PermissionsExt;

        let dir = crate::test_support::temporary_dir();
        let mut config = Config::default();
        config.server.secret_key_file = dir.path().join("relay.key");
        std::fs::write(&config.server.secret_key_file, "").unwrap();
        for (mode, is_warned) in [(0o600, false), (0o644, true)] {
            let permissions = std::fs::Permissions::from_mode(mode);
            std::fs::set_permissions(&config.server.secret_key_file, permissions).unwrap();
            let warnings = config.server_warnings();
            let mentions_the_key = |warning: &&str| warning.contains("server.secret_key_file");
            assert_eq!(warnings.iter().any(mentions_the_key), is_warned, "{mode:o}");
        }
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
    fn ワーカーの数は_0_ならコアの数() {
        let mut config = Config::default();
        assert!(config.worker_count() >= 1);
        config.server.workers = 3;
        assert_eq!(config.worker_count(), 3);
    }
}
