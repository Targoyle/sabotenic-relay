use serde::Serialize;

use crate::config::{Config, Limits};
use crate::version::version;

const PROOF_OF_WORK: u16 = 13;
const SEARCH: u16 = 50;
const NIPS_ALWAYS_IN_EFFECT: [u16; 6] = [1, 9, 11, 40, 45, 70];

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
    #[serde(skip_serializing_if = "str::is_empty")]
    contact: &'a str,
    supported_nips: Vec<u16>,
    #[serde(skip_serializing_if = "str::is_empty")]
    software: &'a str,
    version: String,
    limitation: Limitation,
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
    config.info.restricted_writes || requires_work(&config.limits)
}

fn supported_nips(config: &Config) -> Vec<u16> {
    let mut nips = NIPS_ALWAYS_IN_EFFECT.to_vec();
    nips.extend(requires_work(&config.limits).then_some(PROOF_OF_WORK));
    nips.extend(config.search.enabled.then_some(SEARCH));
    nips.sort_unstable();
    nips
}

pub fn relay_information(config: &Config) -> Result<Vec<u8>, serde_json::Error> {
    let info = &config.info;
    let limits = &config.limits;
    serde_json::to_vec(&RelayInformation {
        name: &info.name,
        description: &info.description,
        banner: &info.banner,
        icon: &info.icon,
        pubkey: &info.pubkey,
        contact: &info.contact,
        supported_nips: supported_nips(config),
        software: &info.software,
        version: version(),
        limitation: Limitation {
            max_message_length: limits.max_message_bytes,
            max_subscriptions: limits.max_subscriptions,
            max_limit: limits.max_limit,
            default_limit: limits.default_limit,
            max_subid_length: limits.max_subid_length,
            max_event_tags: limits.max_event_tags,
            max_content_length: limits.max_content_length,
            min_pow_difficulty: limits.min_pow_difficulty,
            auth_required: false,
            payment_required: false,
            restricted_writes: restricts_writes(config),
            created_at_lower_limit: limits.created_at_past_secs,
            created_at_upper_limit: limits.created_at_future_secs,
        },
    })
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    fn document(config: &Config) -> Value {
        serde_json::from_slice(&relay_information(config).unwrap()).unwrap()
    }

    #[test]
    fn 空の項目は返さない() {
        let document = document(&Config::default());
        assert_eq!(document["name"], "sabotenic-relay");
        for name in [
            "description",
            "pubkey",
            "contact",
            "software",
            "icon",
            "banner",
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
    fn 設定した項目と上限を返す() {
        let mut config = Config::default();
        config.info.contact = "mailto:admin@relay.example".to_owned();
        config.info.software = "https://relay.example/software".to_owned();
        config.limits.max_limit = 77;
        let document = document(&config);
        assert_eq!(document["contact"], "mailto:admin@relay.example");
        assert_eq!(document["software"], "https://relay.example/software");
        assert_eq!(document["version"], version());
        assert_eq!(document["limitation"]["max_limit"], 77);
        assert_eq!(
            document["supported_nips"],
            serde_json::json!([1, 9, 11, 40, 45, 70])
        );
        assert_eq!(document["limitation"]["min_pow_difficulty"], 0);
        assert_eq!(document["limitation"]["restricted_writes"], false);
    }

    #[test]
    fn 検索を有効にしたときだけ_対応していると示す() {
        let mut config = Config::default();
        config.search.enabled = true;
        assert_eq!(
            document(&config)["supported_nips"],
            serde_json::json!([1, 9, 11, 40, 45, 50, 70])
        );
    }

    #[test]
    fn 下限を決めたときだけ_proof_of_work_に対応していると示す() {
        let mut config = Config::default();
        config.limits.min_pow_difficulty = 20;
        assert!(!config.info.restricted_writes);
        let document = document(&config);
        assert_eq!(
            document["supported_nips"],
            serde_json::json!([1, 9, 11, 13, 40, 45, 70])
        );
        assert_eq!(document["limitation"]["min_pow_difficulty"], 20);
        assert_eq!(document["limitation"]["restricted_writes"], true);
    }

    #[test]
    fn 許可する_kind_を決めただけでは_書き込みに条件があると示さない() {
        let mut config = Config::default();
        config.limits.allowed_kinds = vec![1];
        let limitation = &document(&config)["limitation"];
        assert_eq!(limitation["restricted_writes"], false);
    }

    #[test]
    fn 書き込みに条件があると設定すれば_ほかの上限によらずに示す() {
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
