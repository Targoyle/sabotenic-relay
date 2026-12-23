use serde::Deserialize;

use super::{ConfigError, check_interval, invalid};

const MOST_MEMBERS_OF_ALL_GROUPS: usize = 10_000_000;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Groups {
    pub creators: Creators,
    pub max_event_age_secs: u64,
    pub max_groups: usize,
    pub max_members: usize,
    pub max_admins: usize,
    pub max_children: usize,
    pub max_invites: usize,
    pub max_pins: usize,
    pub max_supported_kinds: usize,
    pub max_id_bytes: usize,
    pub max_name_bytes: usize,
    pub max_about_bytes: usize,
    pub max_url_bytes: usize,
    pub max_address_bytes: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Creators {
    #[default]
    Admin,
    Members,
    Anyone,
}

impl Default for Groups {
    fn default() -> Self {
        Self {
            creators: Creators::Admin,
            max_event_age_secs: 3600,
            max_groups: 1000,
            max_members: 1000,
            max_admins: 32,
            max_children: 100,
            max_invites: 32,
            max_pins: 50,
            max_supported_kinds: 100,
            max_id_bytes: 64,
            max_name_bytes: 200,
            max_about_bytes: 4000,
            max_url_bytes: 1000,
            max_address_bytes: 500,
        }
    }
}

impl Groups {
    pub fn validate(&self) -> Result<(), ConfigError> {
        let ranges = [
            ("max_groups", self.max_groups, 1, 100_000),
            ("max_members", self.max_members, 1, 10_000),
            ("max_admins", self.max_admins, 1, 1000),
            ("max_children", self.max_children, 0, 1000),
            ("max_invites", self.max_invites, 0, 1000),
            ("max_pins", self.max_pins, 0, 1000),
            ("max_supported_kinds", self.max_supported_kinds, 0, 1000),
            ("max_id_bytes", self.max_id_bytes, 1, 256),
            ("max_name_bytes", self.max_name_bytes, 1, 4096),
            ("max_about_bytes", self.max_about_bytes, 1, 65_536),
            ("max_url_bytes", self.max_url_bytes, 1, 4096),
            ("max_address_bytes", self.max_address_bytes, 1, 4096),
        ];
        for (name, value, least, most) in ranges {
            if !(least..=most).contains(&value) {
                return invalid(format!("groups.{name} must be between {least} and {most}"));
            }
        }
        if self.max_admins > self.max_members {
            return invalid("groups.max_admins must be at most groups.max_members");
        }
        if self.max_groups.saturating_mul(self.max_members) > MOST_MEMBERS_OF_ALL_GROUPS {
            return invalid(format!(
                "groups.max_groups multiplied by groups.max_members must be at most {MOST_MEMBERS_OF_ALL_GROUPS}"
            ));
        }
        check_interval("groups.max_event_age_secs", self.max_event_age_secs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Groups {
        toml::from_str(text).unwrap_or_else(|error| panic!("読めるはず: {text:?}: {error}"))
    }

    #[test]
    fn 既定では_リレーの管理者だけがグループを作成できる() {
        assert_eq!(read(""), Groups::default());
        assert_eq!(Groups::default().creators, Creators::Admin);
        Groups::default().validate().unwrap();
        for (text, expected) in [
            ("admin", Creators::Admin),
            ("members", Creators::Members),
            ("anyone", Creators::Anyone),
        ] {
            assert_eq!(read(&format!("creators = \"{text}\"")).creators, expected);
        }
        assert!(toml::from_str::<Groups>("creators = \"everyone\"").is_err());
    }

    #[test]
    fn 上限の範囲と組み合わせを確認する() {
        for text in [
            "max_groups = 0",
            "max_groups = 100001",
            "max_members = 0",
            "max_members = 10001",
            "max_admins = 0",
            "max_children = 1001",
            "max_invites = 1001",
            "max_pins = 1001",
            "max_supported_kinds = 1001",
            "max_id_bytes = 0",
            "max_id_bytes = 257",
            "max_name_bytes = 0",
            "max_about_bytes = 65537",
            "max_url_bytes = 4097",
            "max_address_bytes = 0",
            "max_event_age_secs = 31622401",
            "max_admins = 2\nmax_members = 1",
            "max_groups = 10001\nmax_members = 1000",
        ] {
            let result = read(text).validate();
            assert!(matches!(result, Err(ConfigError::Invalid(_))), "{text}");
        }
        for text in [
            "max_children = 0\nmax_invites = 0\nmax_pins = 0\nmax_supported_kinds = 0",
            "max_admins = 1\nmax_members = 1",
            "max_groups = 10000\nmax_members = 1000",
            "max_event_age_secs = 0",
        ] {
            read(text).validate().unwrap();
        }
    }
}
