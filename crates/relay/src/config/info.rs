use serde::Deserialize;

use super::link::{is_uri, is_web_url};
use super::{Config, ConfigError, invalid};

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
    pub terms_of_service: String,
    pub restricted_writes: bool,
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
            terms_of_service: String::new(),
            restricted_writes: false,
        }
    }
}

impl Config {
    pub(super) fn validate_info(&self) -> Result<(), ConfigError> {
        let pubkey = &self.info.pubkey;
        let is_hex64 = pubkey.len() == 64
            && pubkey
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        if !pubkey.is_empty() && !is_hex64 {
            return invalid("info.pubkey must be empty or 64 lowercase hexadecimal digits");
        }
        Ok(())
    }

    pub(super) fn info_warnings(&self) -> Vec<&'static str> {
        let info = &self.info;
        let is_empty_or =
            |has_form: fn(&str) -> bool, text: &str| text.is_empty() || has_form(text);
        [
            (
                is_empty_or(is_web_url, &info.software),
                "info.software is not an http(s) URL; NIP-11 requires the URL of the homepage of the software",
            ),
            (
                is_empty_or(is_web_url, &info.icon),
                "info.icon is not an http(s) URL; NIP-11 defines it as a link to an image",
            ),
            (
                is_empty_or(is_web_url, &info.banner),
                "info.banner is not an http(s) URL; NIP-11 defines it as a link to an image",
            ),
            (
                is_empty_or(is_web_url, &info.terms_of_service),
                "info.terms_of_service is not an http(s) URL; NIP-11 defines it as a link to a text file",
            ),
            (
                is_empty_or(is_uri, &info.contact),
                "info.contact is not a URI; NIP-11 recommends a scheme such as mailto or https",
            ),
        ]
        .into_iter()
        .filter_map(|(is_expected, warning)| (!is_expected).then_some(warning))
        .collect()
    }
}

#[cfg(test)]
mod tests {
    use crate::config::Config;
    use crate::config::tests::assert_invalid;

    #[test]
    fn リンクの項目が_url_の形でなければ_エラーにせず項目ごとに警告する() {
        let warned_by = |text: &str| {
            let config = Config::from_toml(&format!("[info]\n{text}\n")).unwrap();
            let mut warnings = config.warnings();
            warnings.retain(|warning| warning.starts_with("info."));
            warnings
        };
        assert!(warned_by("").is_empty());
        for name in ["software", "icon", "banner", "terms_of_service", "contact"] {
            assert!(warned_by(&format!("{name} = \"https://relay.example/a\"")).is_empty());
            let warnings = warned_by(&format!("{name} = \"relay.example/a\""));
            assert_eq!(warnings.len(), 1, "{name}");
            assert!(warnings[0].starts_with(&format!("info.{name} is not ")));
        }
        let mail = "\"mailto:admin@relay.example\"";
        assert!(warned_by(&format!("contact = {mail}")).is_empty());
        assert_eq!(warned_by(&format!("software = {mail}")).len(), 1);
        assert_eq!(warned_by("contact = \"admin@relay.example\"").len(), 1);
    }

    #[test]
    fn 公開鍵は小文字の_16_進数_64_文字のみ受理する() {
        assert_invalid(&["[info]\npubkey = \"ABC\"\n"]);
    }
}
