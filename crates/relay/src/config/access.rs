use std::path::PathBuf;

use sabotenic_geoip::CountryCode;
use serde::{Deserialize, Deserializer};

use super::server::is_lowercase_header_name;
use super::{Config, ConfigError, invalid};

pub const COUNTRY_NOT_KNOWN: &str = "XX";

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

impl Config {
    pub(super) fn validate_access(&self) -> Result<(), ConfigError> {
        let access = &self.access;
        if !is_lowercase_header_name(&access.country_header) {
            return invalid(
                "access.country_header must be empty or a lowercase header name (letters, digits and -, at most 64 characters)",
            );
        }
        let is_on_port = self.listens_on_port();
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

    pub(super) fn access_warnings(&self) -> Vec<&'static str> {
        let access = &self.access;
        let has_sources = access.uses_header() || access.uses_database();
        [
            (
                has_sources && !access.restricts_countries(),
                "access.allowed_countries is empty, so there is no country restriction; access.country_header and access.geoip_database are not used",
            ),
            (
                access.restricts_countries()
                    && access.uses_database()
                    && self.cannot_tell_clients_apart(),
                "listening on loopback or a Unix domain socket while server.client_ip_header is empty; behind a proxy or tunnel on the same machine, access.geoip_database is looked up with the address of the proxy, and the country of every client is unknown",
            ),
        ]
        .into_iter()
        .filter_map(|(applies, warning)| applies.then_some(warning))
        .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::tests::{assert_invalid, assert_valid};

    #[test]
    fn 国による制限の設定の組み合わせを確認する() {
        assert_invalid(&[
            "[access]\nallowed_countries = [\"JP\"]\n",
            "[access]\nallowed_countries = [\"JP\"]\nunknown_country = \"allow\"\n",
            "[access]\nallowed_countries = [\"JP\"]\ncountry_header = \"x-country\"\n",
            "[access]\ncountry_header = \"x-country\"\n",
            "[server]\nclient_ip_header = \"x-real-ip\"\ntrusted_proxies = [\"127.0.0.1\"]\n[access]\ncountry_header = \"X-Country\"\n",
        ]);
        assert_valid(&[
            "[server]\nclient_ip_header = \"x-real-ip\"\ntrusted_proxies = [\"127.0.0.1\"]\n[access]\nallowed_countries = [\"JP\"]\ncountry_header = \"x-country\"\n",
            "[access]\nallowed_countries = [\"JP\", \"US\"]\ngeoip_database = \"country.mmdb\"\nunknown_country = \"allow\"\n",
            "[access]\ngeoip_database = \"country.mmdb\"\n",
        ]);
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
}
