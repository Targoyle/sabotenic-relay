mod address;
mod headers;
mod limits;
mod log;
mod source_url;

use std::path::{Path, PathBuf};

use serde::Deserialize;

pub use self::address::{RelayAddress, SocketMode, SocketPath};
pub use self::headers::RelayHeaders;
pub use self::limits::Limits;
pub use self::log::{Log, LogLevel};
pub use self::source_url::SourceUrl;

const MAX_SOURCES: usize = 16;

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub wanted: Wanted,
    pub relay: Relay,
    pub sources: Vec<Source>,
    pub limits: Limits,
    pub log: Log,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Wanted {
    pub socket: SocketPath,
    pub unix_socket_mode: SocketMode,
}

impl Default for Wanted {
    fn default() -> Self {
        Self {
            socket: SocketPath::from(PathBuf::from("/run/sabotenic-profiles/wanted.sock")),
            unix_socket_mode: SocketMode::OWNER_AND_GROUP,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Relay {
    pub address: RelayAddress,
    pub headers: RelayHeaders,
}

impl Default for Relay {
    fn default() -> Self {
        Self {
            address: RelayAddress::Unix(PathBuf::from("/run/sabotenic-relay/relay.sock").into()),
            headers: RelayHeaders::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub url: SourceUrl,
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

    fn validate(&self) -> Result<(), ConfigError> {
        self.wanted.socket.validate("wanted.socket")?;
        if let RelayAddress::Unix(path) = &self.relay.address {
            path.validate("relay.address")?;
            if *path == self.wanted.socket {
                return invalid("wanted.socket and relay.address must be different sockets");
            }
        }
        self.validate_sources()?;
        self.limits.validate()
    }

    fn validate_sources(&self) -> Result<(), ConfigError> {
        if self.sources.is_empty() {
            return invalid("at least one [[sources]] table with a url is required");
        }
        if self.sources.len() > MAX_SOURCES {
            return invalid(format!("at most {MAX_SOURCES} [[sources]] are allowed"));
        }
        let repeated = self.sources.iter().enumerate().find(|(index, source)| {
            let earlier = self.sources.iter().take(*index);
            earlier
                .into_iter()
                .any(|one| one.url.leads_to_same(&source.url))
        });
        match repeated {
            Some((_, source)) => invalid(format!("the source {} is listed twice", source.url)),
            None => Ok(()),
        }
    }
}

fn invalid(message: impl Into<String>) -> Result<(), ConfigError> {
    Err(ConfigError::Invalid(message.into()))
}

#[cfg(test)]
mod tests;
