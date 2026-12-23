use serde::Deserialize;

use super::{Config, ConfigError, invalid};

const ALWAYS_SUPPORTED: [u16; 2] = [1, 11];

#[derive(Debug, Clone, Copy)]
struct Need {
    nip: &'static str,
    is_enabled: bool,
    setting: &'static str,
    is_set: bool,
}

impl Need {
    fn check(self) -> Result<(), ConfigError> {
        let Self {
            nip,
            is_enabled,
            setting,
            is_set,
        } = self;
        if is_enabled && !is_set {
            return invalid(format!(
                "nips.{nip} is true but {setting} is empty; set {setting}, or set nips.{nip} to false"
            ));
        }
        Ok(())
    }
}

macro_rules! define_nips {
    ($(
        $key:ident: $number:literal $(and $also:literal)* = $default:literal
        $(, needs $section:ident.$item:ident)?;
    )+) => {
        #[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
        #[serde(default, deny_unknown_fields)]
        pub struct Nips {
            $(pub $key: bool,)+
        }

        impl Default for Nips {
            fn default() -> Self {
                Self { $($key: $default,)+ }
            }
        }

        impl Nips {
            pub fn supported(&self) -> Vec<u16> {
                let optional: [(bool, &[u16]); _] =
                    [$((self.$key, &[$number, $($also,)*]),)+];
                let mut numbers: Vec<u16> = optional
                    .into_iter()
                    .filter(|(is_enabled, _)| *is_enabled)
                    .flat_map(|(_, numbers)| numbers)
                    .chain(&ALWAYS_SUPPORTED)
                    .copied()
                    .collect();
                numbers.sort_unstable();
                numbers.dedup();
                numbers
            }
        }

        impl Config {
            fn needs_of_nips(&self) -> Vec<Need> {
                vec![$($(Need {
                    nip: stringify!($key),
                    is_enabled: self.nips.$key,
                    setting: concat!(stringify!($section), ".", stringify!($item)),
                    is_set: self.$section.$item.is_some(),
                },)?)+]
            }
        }
    };
}

define_nips! {
    nip09: 9 = true;
    nip13: 13 = false;
    nip40: 40 = true;
    nip42: 42 = false, needs server.public_url;
    nip45: 45 = true;
    nip50: 50 = false;
    nip67: 67 = true;
    nip70: 70 = true;
    nip86: 86 and 98 = false, needs server.public_url;
}

impl Config {
    pub(super) fn validate_nips(&self) -> Result<(), ConfigError> {
        self.needs_of_nips().into_iter().try_for_each(Need::check)?;
        match (self.nips.nip13, self.limits.min_pow_difficulty) {
            (true, 0) => invalid(
                "nips.nip13 is true but limits.min_pow_difficulty is 0, so no work is required; set limits.min_pow_difficulty to at least 1, or set nips.nip13 to false",
            ),
            (false, 1..) => invalid(
                "limits.min_pow_difficulty is at least 1 but nips.nip13 is false, so the difficulty has no effect; set nips.nip13 to true, or set limits.min_pow_difficulty to 0",
            ),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::tests::{assert_invalid, assert_valid, keys_accepted_in};

    #[test]
    fn キーの番号と_対応する_nip_の番号は一致し_有効なときだけ載る() {
        for key in keys_accepted_in("[nips]") {
            let number: u16 = key.strip_prefix("nip").unwrap().parse().unwrap();
            for is_enabled in [true, false] {
                let nips: Nips = toml::from_str(&format!("{key} = {is_enabled}")).unwrap();
                let supported = nips.supported();
                assert_eq!(supported.contains(&number), is_enabled, "{key}");
                assert!(supported.is_sorted(), "{supported:?}");
                assert!(supported.contains(&1) && supported.contains(&11));
            }
        }
    }

    #[test]
    fn 管理_api_を有効にすると_認証に使う_nip_98_も載る() {
        let supported = |nip86| {
            let nips = Nips {
                nip86,
                ..Nips::default()
            };
            nips.supported()
        };
        assert!(supported(true).ends_with(&[86, 98]));
        assert!(!supported(false).contains(&98));
    }

    #[test]
    fn nip_01_と_nip_11_は切り替えられない() {
        for key in ["nip01", "nip11"] {
            let result = Config::from_toml(&format!("[nips]\n{key} = false\n"));
            assert!(matches!(result, Err(ConfigError::Parse(_))), "{key}");
        }
    }

    #[test]
    fn 有効な_nip_が必要とする項目が空ならエラーにする() {
        let need = |is_enabled, is_set| Need {
            nip: "nip98",
            is_enabled,
            setting: "server.public_url",
            is_set,
        };
        for (is_enabled, is_set) in [(true, true), (false, true), (false, false)] {
            need(is_enabled, is_set).check().unwrap();
        }
        assert_eq!(
            need(true, false).check().unwrap_err().to_string(),
            "invalid configuration value: nips.nip98 is true but server.public_url is empty; \
             set server.public_url, or set nips.nip98 to false"
        );
    }

    #[test]
    fn proof_of_work_は_フラグと最小難易度の片方だけを設定するとエラーにする() {
        assert_invalid(&[
            "[nips]\nnip13 = true\n",
            "[limits]\nmin_pow_difficulty = 1\n",
            "[limits]\nmin_pow_difficulty = 20\n[nips]\nnip13 = false\n",
        ]);
        assert_valid(&[
            "[limits]\nmin_pow_difficulty = 0\n[nips]\nnip13 = false\n",
            "[limits]\nmin_pow_difficulty = 1\n[nips]\nnip13 = true\n",
            "[limits]\nmin_pow_difficulty = 256\n[nips]\nnip13 = true\n",
        ]);
    }
}
