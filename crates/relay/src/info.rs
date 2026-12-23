use sabotenic_proto::{Pubkey, hex};
use serde::Serialize;

use crate::config::{Config, Limits};
use crate::version::version;

#[derive(Serialize)]
struct RelayInformation<'a> {
    #[serde(skip_serializing_if = "str::is_empty")]
    name: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    description: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    banner: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    icon: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    pubkey: &'a str,
    #[serde(rename = "self", skip_serializing_if = "Option::is_none")]
    relay_pubkey: Option<String>,
    #[serde(skip_serializing_if = "str::is_empty")]
    contact: &'a str,
    supported_nips: Vec<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    nip29: Option<GroupFeatures>,
    #[serde(skip_serializing_if = "str::is_empty")]
    software: &'a str,
    version: String,
    #[serde(skip_serializing_if = "str::is_empty")]
    terms_of_service: &'a str,
    limitation: Limitation,
}

#[derive(Serialize)]
struct GroupFeatures {
    subgroups: bool,
}

#[derive(Serialize)]
struct Limitation {
    max_message_length: usize,
    max_subscriptions: usize,
    max_limit: u64,
    default_limit: u64,
    max_subid_length: usize,
    max_event_tags: usize,
    #[serde(skip_serializing_if = "is_unlimited")]
    max_content_length: usize,
    min_pow_difficulty: u32,
    auth_required: bool,
    payment_required: bool,
    restricted_writes: bool,
    #[serde(skip_serializing_if = "is_unlimited")]
    created_at_lower_limit: u64,
    #[serde(skip_serializing_if = "is_unlimited")]
    created_at_upper_limit: u64,
}

fn is_unlimited<T: Default + PartialEq>(limit: &T) -> bool {
    *limit == T::default()
}

fn requires_work(limits: &Limits) -> bool {
    limits.min_pow_difficulty > 0
}

fn restricts_writes(config: &Config) -> bool {
    config.info.restricted_writes
        || config.management.only_allowed_pubkeys_can_write
        || requires_work(&config.limits)
}

pub fn relay_information(
    config: &Config,
    relay_pubkey: Option<&Pubkey>,
) -> Result<Vec<u8>, serde_json::Error> {
    let info = &config.info;
    let limits = &config.limits;
    serde_json::to_vec(&RelayInformation {
        name: &info.name,
        description: &info.description,
        banner: &info.banner,
        icon: &info.icon,
        pubkey: &info.pubkey,
        relay_pubkey: relay_pubkey.map(|pubkey| hex::encode(pubkey)),
        contact: &info.contact,
        supported_nips: config.nips.supported(),
        nip29: config
            .nips
            .nip29
            .then_some(GroupFeatures { subgroups: true }),
        software: &info.software,
        version: version(),
        terms_of_service: &info.terms_of_service,
        limitation: Limitation {
            max_message_length: limits.max_message_bytes,
            max_subscriptions: limits.max_subscriptions,
            max_limit: limits.max_limit,
            default_limit: limits.default_limit,
            max_subid_length: limits.max_subid_length,
            max_event_tags: limits.max_event_tags,
            max_content_length: limits.max_content_length,
            min_pow_difficulty: limits.min_pow_difficulty,
            auth_required: config.auth.is_required_for_everything(),
            payment_required: false,
            restricted_writes: restricts_writes(config),
            created_at_lower_limit: limits.created_at_past_secs,
            created_at_upper_limit: limits.created_at_future_secs,
        },
    })
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn document(config: &Config) -> Value {
        serde_json::from_slice(&relay_information(config, None).unwrap()).unwrap()
    }

    #[test]
    fn 空の項目は返さない() {
        let document = document(&Config::default());
        assert_eq!(document["name"], "sabotenic-relay");
        for name in [
            "description",
            "pubkey",
            "self",
            "contact",
            "software",
            "icon",
            "banner",
            "terms_of_service",
        ] {
            assert!(document.get(name).is_none(), "{name}");
        }
        assert!(
            document["limitation"]
                .get("created_at_lower_limit")
                .is_none()
        );
        assert_eq!(document["limitation"]["created_at_upper_limit"], 900);
    }

    #[test]
    fn リレー自身の公開鍵は_管理者の公開鍵とは別の項目で示す() {
        let mut config = Config::default();
        config.info.pubkey = "0a".repeat(32);
        let json = relay_information(&config, Some(&[0x0b; 32])).unwrap();
        let document: Value = serde_json::from_slice(&json).unwrap();
        assert_eq!(document["pubkey"], "0a".repeat(32));
        assert_eq!(document["self"], "0b".repeat(32));
    }

    #[test]
    fn 設定した項目と上限を返す() {
        let mut config = Config::default();
        config.info.contact = "mailto:admin@relay.example".to_owned();
        config.info.software = "https://relay.example/software".to_owned();
        config.info.terms_of_service = "https://relay.example/terms.txt".to_owned();
        config.limits.max_limit = 77;
        let document = document(&config);
        assert_eq!(document["contact"], "mailto:admin@relay.example");
        assert_eq!(document["software"], "https://relay.example/software");
        assert_eq!(document["version"], version());
        assert_eq!(
            document["terms_of_service"],
            "https://relay.example/terms.txt"
        );
        assert_eq!(document["limitation"]["max_limit"], 77);
        assert_eq!(document["limitation"]["min_pow_difficulty"], 0);
        assert_eq!(document["limitation"]["restricted_writes"], false);
    }

    #[test]
    fn 対応する_nip_は_フラグで有効にしたものだけを示す() {
        let mut config = Config::default();
        let supported = |config: &Config| document(config)["supported_nips"].clone();
        assert_eq!(supported(&config), json!(config.nips.supported()));
        config.nips.nip09 = false;
        config.nips.nip50 = true;
        assert_eq!(supported(&config), json!(config.nips.supported()));
    }

    #[test]
    fn proof_of_work_を求めるときは_最小難易度と書き込みの条件を示す() {
        let mut config = Config::default();
        config.nips.nip13 = true;
        config.limits.min_pow_difficulty = 20;
        assert!(!config.info.restricted_writes);
        let document = document(&config);
        assert_eq!(document["limitation"]["min_pow_difficulty"], 20);
        assert_eq!(document["limitation"]["restricted_writes"], true);
    }

    #[test]
    fn 読み書きの両方に認証を求めるときだけ_auth_required_を示し_書き込みの条件には数えない() {
        let mut config = Config::default();
        for (to_read, to_write) in [(false, false), (true, false), (false, true), (true, true)] {
            config.auth.required_to_read = to_read;
            config.auth.required_to_write = to_write;
            let limitation = &document(&config)["limitation"];
            assert_eq!(limitation["auth_required"], to_read && to_write);
            assert_eq!(limitation["restricted_writes"], false);
        }
    }

    #[test]
    fn 許可する_kind_を指定しただけでは_書き込みに条件があると示さない() {
        let mut config = Config::default();
        config.limits.allowed_kinds = vec![1];
        let limitation = &document(&config)["limitation"];
        assert_eq!(limitation["restricted_writes"], false);
    }

    #[test]
    fn 書き込みに条件があると設定すれば_他の上限によらず示す() {
        let mut config = Config::default();
        config.info.restricted_writes = true;
        for allowed_kinds in [vec![], vec![1]] {
            config.limits.allowed_kinds = allowed_kinds;
            let limitation = &document(&config)["limitation"];
            assert_eq!(limitation["restricted_writes"], true);
            assert_eq!(limitation["min_pow_difficulty"], 0);
        }
    }

    #[test]
    fn 許可した公開鍵だけが書き込めるときは_書き込みに条件があると示す() {
        let mut config = Config::default();
        config.management.only_allowed_pubkeys_can_write = true;
        assert!(!config.info.restricted_writes);
        let limitation = &document(&config)["limitation"];
        assert_eq!(limitation["restricted_writes"], true);
    }

    #[test]
    fn 本文の長さは_すべての_kind_に効く上限だけを載せ_条件には数えない() {
        let mut config = Config::default();
        config.limits.max_content_length_by_kind = [(1, 280)].into();
        config.limits.refuse_data_urls = true;
        let limitation = &document(&config)["limitation"];
        assert!(limitation.get("max_content_length").is_none());
        assert_eq!(limitation["restricted_writes"], false);

        config.limits.max_content_length = 5000;
        let limitation = &document(&config)["limitation"];
        assert_eq!(limitation["max_content_length"], 5000);
        assert_eq!(limitation["restricted_writes"], false);
    }
}
