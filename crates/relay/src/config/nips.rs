use serde::Deserialize;

use super::{Config, ConfigError, invalid};

const ALWAYS_SUPPORTED: [u16; 2] = [1, 11];

#[derive(Debug, Clone, Copy)]
struct Need {
    nip: &'static str,
    is_enabled: bool,
    is_met: bool,
    problem: &'static str,
    remedy: &'static str,
}

impl Need {
    fn check(self) -> Result<(), ConfigError> {
        let Self {
            nip,
            is_enabled,
            is_met,
            problem,
            remedy,
        } = self;
        if is_enabled && !is_met {
            return invalid(format!(
                "nips.{nip} is true but {problem}; {remedy}, or set nips.{nip} to false"
            ));
        }
        Ok(())
    }
}

macro_rules! define_nips {
    ($(
        $key:ident: $($number:literal),+ = $default:literal
        $(, needs $section:ident.$item:ident)?
        $(, requires $required:ident)?;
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
                let mut numbers = ALWAYS_SUPPORTED.to_vec();
                $(if self.$key {
                    numbers.extend([$($number),+]);
                })+
                numbers.sort_unstable();
                numbers.dedup();
                numbers
            }
        }

        impl Config {
            fn needs_of_nips(&self) -> Vec<Need> {
                vec![$(
                    $(Need {
                        nip: stringify!($key),
                        is_enabled: self.nips.$key,
                        is_met: self.$section.$item.is_some(),
                        problem: concat!(stringify!($section), ".", stringify!($item), " is empty"),
                        remedy: concat!("set ", stringify!($section), ".", stringify!($item)),
                    },)?
                    $(Need {
                        nip: stringify!($key),
                        is_enabled: self.nips.$key,
                        is_met: self.nips.$required,
                        problem: concat!("nips.", stringify!($required), " is false"),
                        remedy: concat!("set nips.", stringify!($required), " to true"),
                    },)?
                )+]
            }
        }
    };
}

define_nips! {
    nip04: 4 = false, requires nip42;
    nip09: 9 = true;
    nip13: 13 = false;
    nip29: 29 = false, requires nip42;
    nip37: 37 = false, requires nip42;
    nip40: 40 = true;
    nip42: 42 = false, needs server.public_url;
    nip43: 43 = false, requires nip42;
    nip45: 45 = true;
    nip50: 50 = false;
    nip59: 17, 59 = false, requires nip42;
    nip62: 62 = false, needs server.public_url;
    nip67: 67 = true;
    nip70: 70 = true;
    nip77: 77 = false;
    nip78: 78 = false, requires nip42;
    nip86: 86, 98 = false, needs server.public_url;
}

impl Config {
    fn validate_membership(&self) -> Result<(), ConfigError> {
        if !self.nips.nip43 {
            return Ok(());
        }
        let missing = [
            (
                !self.nips.nip70,
                "nips.nip70 is false; set nips.nip70 to true",
            ),
            (
                self.server.secret_key_file.as_os_str().is_empty(),
                "server.secret_key_file is empty, so the relay cannot sign the member list; set server.secret_key_file",
            ),
            (
                self.management.state_file.as_os_str().is_empty(),
                "management.state_file, which has the members, is empty; set management.state_file",
            ),
        ];
        match missing.into_iter().find(|(is_missing, _)| *is_missing) {
            Some((_, problem)) => invalid(format!(
                "nips.nip43 is true but {problem}, or set nips.nip43 to false"
            )),
            None => Ok(()),
        }
    }

    pub(super) fn membership_warnings(&self) -> Vec<&'static str> {
        let cannot_be_managed = (!self.nips.nip86).then_some(
            "nips.nip43 is true but nips.nip86 is false; invite codes and roles can only be changed by editing management.state_file while the relay is stopped",
        );
        let keeps_deleted_roles = (!self.nips.nip09).then_some(
            "nips.nip43 is true but nips.nip09 is false; the definitions of deleted roles stay stored",
        );
        [cannot_be_managed, keeps_deleted_roles]
            .into_iter()
            .flatten()
            .filter(|_| self.nips.nip43)
            .collect()
    }

    pub(super) fn validate_nips(&self) -> Result<(), ConfigError> {
        self.needs_of_nips().into_iter().try_for_each(Need::check)?;
        self.validate_membership()?;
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
    use std::collections::BTreeSet;

    use super::*;
    use crate::config::tests::{EXAMPLE, assert_invalid, assert_valid, keys_accepted_in};

    const PROJECT_README: &str = include_str!("../../../../README.md");
    const RELAY_README: &str = include_str!("../../README.md");
    const ARCHITECTURE: &str = include_str!("../../../../docs/architecture.md");

    fn table_in<'a>(document: &'a str, heading: &str) -> Vec<Vec<&'a str>> {
        let (_, section) = document.split_once(&format!("\n{heading}\n")).unwrap();
        let rows = section.lines().skip_while(|line| !line.starts_with('|'));
        rows.take_while(|line| line.starts_with('|'))
            .skip(2)
            .map(|line| line.trim_matches('|').split('|').map(str::trim).collect())
            .collect()
    }

    fn numbers_in(cell: &str) -> BTreeSet<u16> {
        cell.split('、').map(|nip| nip.parse().unwrap()).collect()
    }

    fn supported_with(keys: &str) -> BTreeSet<u16> {
        let nips: Nips = toml::from_str(keys).unwrap();
        nips.supported().into_iter().collect()
    }

    #[test]
    fn 文書の対応する_nip_の表は_番号と既定値が実装と一致する() {
        let enable = |key: &String| format!("{key} = true\n");
        let all: String = keys_accepted_in("[nips]").iter().map(enable).collect();
        let (all, by_default) = (supported_with(&all), supported_with(""));
        for document in [PROJECT_README, ARCHITECTURE] {
            let mut listed = Vec::new();
            for row in table_in(document, "## 対応する NIP") {
                let numbers = numbers_in(row[0]);
                let expected = match numbers {
                    _ if numbers.iter().all(|nip| ALWAYS_SUPPORTED.contains(nip)) => "常に有効",
                    _ if numbers.is_subset(&by_default) => "有効",
                    _ if numbers.is_disjoint(&by_default) => "無効",
                    _ => "番号ごとに異なる",
                };
                assert_eq!(row[2], expected, "{row:?}");
                listed.extend(numbers);
            }
            listed.sort_unstable();
            assert_eq!(listed, Vec::from_iter(all.iter().copied()));
        }
        let shown = format!("nips={:?}", Nips::default().supported());
        assert!(RELAY_README.contains(&shown), "{shown}");
    }

    #[test]
    fn 直下の_readme_の表は_切り替えるキーと必要な設定の有無が実装と一致する() {
        let mut keys = BTreeSet::new();
        for row in table_in(PROJECT_README, "## 対応する NIP") {
            let Some(key) = row[3].strip_prefix("`nips.") else {
                assert_eq!((row[2], row[3]), ("常に有効", ""), "{row:?}");
                continue;
            };
            let key = key.strip_suffix('`').unwrap();
            let of = |value| supported_with(&format!("{key} = {value}"));
            let switched = &of(true) - &of(false);
            assert_eq!(switched, numbers_in(row[0]), "{row:?}");
            let enabled = Config::from_toml(&format!("[nips]\n{key} = true\n"));
            assert_eq!(enabled.is_ok(), row[4].is_empty(), "{row:?}");
            keys.insert(key.to_owned());
        }
        assert_eq!(keys, keys_accepted_in("[nips]"));
    }

    #[test]
    fn 無効にしたときの動作の表は_全部のキーと既定値を示す() {
        let example: toml::Table = EXAMPLE.parse().unwrap();
        let expected: BTreeSet<_> = (example["nips"].as_table().unwrap().iter())
            .map(|(key, value)| (format!("`{key}`"), value.to_string()))
            .collect();
        let rows = table_in(RELAY_README, "## NIP ごとの有効・無効");
        let listed: BTreeSet<_> = (rows.iter())
            .map(|row| (row[0].to_owned(), row[1].to_owned()))
            .collect();
        assert_eq!(rows.len(), listed.len());
        assert_eq!(listed, expected);
    }

    #[test]
    fn 直下の_readme_の設定例は読める() {
        let examples: Vec<_> = (PROJECT_README.split("```toml\n").skip(1))
            .map(|rest| rest.split_once("```").unwrap().0)
            .collect();
        assert!(!examples.is_empty());
        assert_valid(&examples);
    }

    #[test]
    fn キーの番号と_対応する_nip_の番号は一致し_有効なときだけ載る() {
        for key in keys_accepted_in("[nips]") {
            let number: u16 = key.strip_prefix("nip").unwrap().parse().unwrap();
            for is_enabled in [true, false] {
                let nips: Nips = toml::from_str(&format!("{key} = {is_enabled}")).unwrap();
                let supported = nips.supported();
                assert_eq!(supported.contains(&number), is_enabled, "{key}");
                let direct_messages = is_enabled && key == "nip59";
                assert_eq!(supported.contains(&17), direct_messages, "{key}");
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
        let need = |is_enabled, is_met| Need {
            nip: "nip98",
            is_enabled,
            is_met,
            problem: "server.public_url is empty",
            remedy: "set server.public_url",
        };
        for (is_enabled, is_met) in [(true, true), (false, true), (false, false)] {
            need(is_enabled, is_met).check().unwrap();
        }
        assert_eq!(
            need(true, false).check().unwrap_err().to_string(),
            "invalid configuration value: nips.nip98 is true but server.public_url is empty; \
             set server.public_url, or set nips.nip98 to false"
        );
    }

    #[test]
    fn メンバー管理は_認証と保護と鍵と状態のファイルがそろわなければ有効にできない() {
        let complete = [
            ("server", "public_url = \"wss://relay.example\""),
            ("server", "secret_key_file = \"relay.key\""),
            ("management", "state_file = \"state.json\""),
            ("nips", "nip42 = true"),
            ("nips", "nip70 = true"),
        ];
        let text = |items: &[(&str, &str)]| {
            let mut text = String::new();
            for section in ["server", "management", "nips"] {
                text += &format!("[{section}]\n");
                for (_, item) in items.iter().filter(|(of, _)| *of == section) {
                    text += &format!("{item}\n");
                }
            }
            text + "nip43 = true\n"
        };
        assert_valid(&[&text(&complete)]);
        for missing in 0..complete.len() - 1 {
            let mut items = complete.to_vec();
            items.remove(missing);
            assert_invalid(&[&text(&items)]);
        }
        let mut without_protection = complete.to_vec();
        without_protection[4] = ("nips", "nip70 = false");
        assert_invalid(&[&text(&without_protection)]);
    }

    #[test]
    fn 管理_api_か削除依頼が無効なら_メンバー管理について警告する() {
        let warnings = |nip43, others| {
            let mut config = Config::default();
            config.nips.nip43 = nip43;
            config.nips.nip86 = others;
            config.nips.nip09 = others;
            config.membership_warnings().len()
        };
        assert_eq!(warnings(true, true), 0);
        assert_eq!(warnings(true, false), 2);
        assert_eq!(warnings(false, false), 0);
    }

    #[test]
    fn 閲覧の制限に使う_nip_は_認証が無効ならエラーにする() {
        let with_auth = "nip42 = true\n[server]\npublic_url = \"wss://relay.example/\"\n";
        for nip in ["nip04", "nip37", "nip59", "nip78"] {
            let enabled = format!("[nips]\n{nip} = true\n");
            assert_eq!(
                Config::from_toml(&enabled).unwrap_err().to_string(),
                format!(
                    "invalid configuration value: nips.{nip} is true but nips.nip42 is false; \
                     set nips.nip42 to true, or set nips.{nip} to false"
                )
            );
            assert_valid(&[&format!("{enabled}{with_auth}")]);
        }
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
