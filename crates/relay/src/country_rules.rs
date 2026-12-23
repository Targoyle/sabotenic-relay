use std::sync::{Arc, Mutex, PoisonError};

use sabotenic_geoip::CountryCode;
use sabotenic_ws::{Request, SingleHeader};
use tokio::time::Instant;

use crate::client_address::Source;
use crate::config::{Access, COUNTRY_NOT_KNOWN, UnknownCountry};
use crate::country_database::{CountryDatabaseFile, LoadError};
use crate::repeated::RepeatedReports;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum CountryRefusal {
    #[error("country in the proxy header is not allowed")]
    HeaderSaysElsewhere,
    #[error("country is unknown from the proxy header")]
    HeaderDoesNotTell,
    #[error("country in the database is not allowed")]
    DatabaseSaysElsewhere,
    #[error("country is unknown from the database")]
    DatabaseDoesNotTell,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Checked {
    pub country: Option<CountryCode>,
    pub result: Result<(), CountryRefusal>,
}

#[derive(Debug)]
pub struct CountryRules {
    allowed: Vec<CountryCode>,
    header: Option<String>,
    database: Option<Arc<CountryDatabaseFile>>,
    unknown_country: UnknownCountry,
    refusals: Mutex<RepeatedReports<CountryRefusal>>,
}

impl CountryRules {
    pub fn load(access: &Access) -> Result<Option<Self>, LoadError> {
        if !access.restricts_countries() {
            return Ok(None);
        }
        let allowed = access.allowed_countries.clone();
        let database = match access.geoip_database.as_path() {
            path if path.as_os_str().is_empty() => None,
            path => Some(Arc::new(CountryDatabaseFile::load(path, &allowed)?)),
        };
        Ok(Some(Self {
            allowed,
            header: (!access.country_header.is_empty()).then(|| access.country_header.clone()),
            database,
            unknown_country: access.unknown_country,
            refusals: Mutex::default(),
        }))
    }

    pub fn database(&self) -> Option<&Arc<CountryDatabaseFile>> {
        self.database.as_ref()
    }

    pub fn check(
        &self,
        source: Source,
        is_from_trusted_proxy: bool,
        request: &Request<'_>,
    ) -> Checked {
        let mut country = None;
        let result = self.check_each(source, is_from_trusted_proxy, request, &mut country);
        Checked { country, result }
    }

    fn check_each(
        &self,
        source: Source,
        is_from_trusted_proxy: bool,
        request: &Request<'_>,
        last_known: &mut Option<CountryCode>,
    ) -> Result<(), CountryRefusal> {
        if let Some(header) = &self.header {
            let country = is_from_trusted_proxy
                .then(|| country_written_by_proxy(request, header))
                .flatten();
            *last_known = country;
            self.judge(
                country,
                CountryRefusal::HeaderSaysElsewhere,
                CountryRefusal::HeaderDoesNotTell,
            )?;
        }
        if let Some(database) = &self.database {
            let country = country_in_database(database, source);
            *last_known = country.or(*last_known);
            self.judge(
                country,
                CountryRefusal::DatabaseSaysElsewhere,
                CountryRefusal::DatabaseDoesNotTell,
            )?;
        }
        Ok(())
    }

    fn judge(
        &self,
        country: Option<CountryCode>,
        if_elsewhere: CountryRefusal,
        if_unknown: CountryRefusal,
    ) -> Result<(), CountryRefusal> {
        match (country, self.unknown_country) {
            (Some(country), _) if self.allowed.contains(&country) => Ok(()),
            (Some(_), _) => Err(if_elsewhere),
            (None, UnknownCountry::Allow) => Ok(()),
            (None, UnknownCountry::Deny) => Err(if_unknown),
        }
    }

    pub fn report(&self, refusal: CountryRefusal, source: Source) {
        tracing::debug!(%source, reason = %refusal, "refused a request because of the country restriction");
        let due = self
            .refusals
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .due(refusal, Instant::now());
        if let Some(unreported) = due {
            tracing::info!(reason = %refusal, unreported, "refusing requests because of the country restriction");
        }
    }
}

fn country_written_by_proxy(request: &Request<'_>, header: &str) -> Option<CountryCode> {
    match request.unique_header(header) {
        SingleHeader::One(value) => {
            CountryCode::from_letters(value).filter(|code| code.as_str() != COUNTRY_NOT_KNOWN)
        }
        SingleHeader::Missing | SingleHeader::Duplicate => None,
    }
}

fn country_in_database(database: &CountryDatabaseFile, source: Source) -> Option<CountryCode> {
    database.country(source.address()?).unwrap_or_else(|error| {
        tracing::debug!(%source, %error, "record for this source in the country database is corrupt");
        None
    })
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;
    use std::path::Path;
    use std::time::Duration;

    use sabotenic_ws::parse_request;

    use super::*;
    use crate::repeated::REPORT_SAME_EVENT_EVERY;
    use crate::test_support::{TemporaryDir, country, country_database, temporary_dir};

    const HEADER: &str = "x-country";
    const IN_JAPAN: &str = "192.0.2.1";
    const ABROAD: &str = "198.51.100.1";
    const NOT_LISTED: &str = "203.0.113.1";

    fn only_japan(header: &str, database: &Path, unknown_country: UnknownCountry) -> CountryRules {
        let access = Access {
            allowed_countries: vec![country("JP")],
            country_header: header.to_owned(),
            geoip_database: database.to_owned(),
            unknown_country,
        };
        CountryRules::load(&access).unwrap().unwrap()
    }

    fn by_header(unknown_country: UnknownCountry) -> CountryRules {
        only_japan(HEADER, Path::new(""), unknown_country)
    }

    fn with_database(
        header: &str,
        unknown_country: UnknownCountry,
    ) -> (CountryRules, TemporaryDir) {
        let dir = temporary_dir();
        let path = dir.path().join("country.mmdb");
        let database = country_database(&[
            (IN_JAPAN, 24, "JP"),
            (ABROAD, 24, "US"),
            ("2001:db8::", 32, "JP"),
        ]);
        std::fs::write(&path, database).unwrap();
        (only_japan(header, &path, unknown_country), dir)
    }

    fn check(
        rules: &CountryRules,
        address: &str,
        is_from_trusted_proxy: bool,
        countries: &[&str],
    ) -> Result<(), CountryRefusal> {
        check_with_country(rules, address, is_from_trusted_proxy, countries).result
    }

    fn check_with_country(
        rules: &CountryRules,
        address: &str,
        is_from_trusted_proxy: bool,
        countries: &[&str],
    ) -> Checked {
        let mut head = "GET / HTTP/1.1\r\nHost: relay.example\r\n".to_owned();
        for country in countries {
            head += &format!("X-Country: {country}\r\n");
        }
        head += "\r\n";
        let request = parse_request(head.as_bytes(), 8192).unwrap().unwrap();
        let source = address.parse::<IpAddr>().unwrap().into();
        rules.check(source, is_from_trusted_proxy, &request)
    }

    #[test]
    fn 国を決めていなければ_データベースも読まない() {
        let access = Access {
            country_header: HEADER.to_owned(),
            geoip_database: "無いファイル".into(),
            ..Access::default()
        };
        assert!(CountryRules::load(&access).unwrap().is_none());
    }

    #[test]
    fn リバースプロキシのヘッダーだけで判定する() {
        for unknown_country in [UnknownCountry::Deny, UnknownCountry::Allow] {
            let rules = by_header(unknown_country);
            for country in ["JP", "jp"] {
                assert_eq!(check(&rules, ABROAD, true, &[country]), Ok(()));
            }
            assert_eq!(
                check(&rules, IN_JAPAN, true, &["US"]),
                Err(CountryRefusal::HeaderSaysElsewhere)
            );
        }
    }

    #[test]
    fn ヘッダーから国が分からないときは_設定に従う() {
        let unknown: [&[&str]; 9] = [
            &[],
            &["JP", "JP"],
            &["JP", "US"],
            &[""],
            &["XX"],
            &["xx"],
            &["T1"],
            &["JPN"],
            &["JP, US"],
        ];
        for countries in unknown {
            assert_eq!(
                check(&by_header(UnknownCountry::Deny), IN_JAPAN, true, countries),
                Err(CountryRefusal::HeaderDoesNotTell),
                "{countries:?}"
            );
            assert_eq!(
                check(&by_header(UnknownCountry::Allow), IN_JAPAN, true, countries),
                Ok(()),
                "{countries:?}"
            );
        }
    }

    #[test]
    fn 信頼しない相手が付与したヘッダーは無視して不明扱いとする() {
        for country in ["JP", "US"] {
            assert_eq!(
                check(
                    &by_header(UnknownCountry::Deny),
                    IN_JAPAN,
                    false,
                    &[country]
                ),
                Err(CountryRefusal::HeaderDoesNotTell)
            );
            assert_eq!(
                check(
                    &by_header(UnknownCountry::Allow),
                    IN_JAPAN,
                    false,
                    &[country]
                ),
                Ok(())
            );
        }
    }

    #[test]
    fn データベースだけで決める() {
        for unknown_country in [UnknownCountry::Deny, UnknownCountry::Allow] {
            let (rules, _dir) = with_database("", unknown_country);
            let if_unknown = match unknown_country {
                UnknownCountry::Deny => Err(CountryRefusal::DatabaseDoesNotTell),
                UnknownCountry::Allow => Ok(()),
            };
            for (address, expected) in [
                (IN_JAPAN, Ok(())),
                ("::ffff:192.0.2.1", Ok(())),
                ("2001:db8::1", Ok(())),
                (ABROAD, Err(CountryRefusal::DatabaseSaysElsewhere)),
                (NOT_LISTED, if_unknown),
                ("127.0.0.1", if_unknown),
                ("2001:db9::1", if_unknown),
            ] {
                assert_eq!(check(&rules, address, true, &["US"]), expected, "{address}");
                assert_eq!(check(&rules, address, false, &[]), expected, "{address}");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn アドレスの無い接続元は_データベースでは分からないものとする() {
        let request = parse_request(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n", 8192);
        let request = request.unwrap().unwrap();
        for (unknown_country, expected) in [
            (
                UnknownCountry::Deny,
                Err(CountryRefusal::DatabaseDoesNotTell),
            ),
            (UnknownCountry::Allow, Ok(())),
        ] {
            let (rules, _dir) = with_database("", unknown_country);
            let checked = rules.check(Source::UnixSocket, true, &request);
            assert_eq!(checked.result, expected);
            assert_eq!(checked.country, None);
        }
    }

    #[test]
    fn 両方設定時はどちらも許可対象国と判定した場合のみ受理する() {
        let (strict, _dir) = with_database(HEADER, UnknownCountry::Deny);
        let (lenient, _dir) = with_database(HEADER, UnknownCountry::Allow);
        let elsewhere_by_header = Err(CountryRefusal::HeaderSaysElsewhere);
        let elsewhere_by_database = Err(CountryRefusal::DatabaseSaysElsewhere);
        let unknown_by_header = Err(CountryRefusal::HeaderDoesNotTell);
        let unknown_by_database = Err(CountryRefusal::DatabaseDoesNotTell);
        for (address, country, expected, expected_if_lenient) in [
            (IN_JAPAN, "JP", Ok(()), Ok(())),
            (IN_JAPAN, "US", elsewhere_by_header, elsewhere_by_header),
            (ABROAD, "JP", elsewhere_by_database, elsewhere_by_database),
            (ABROAD, "US", elsewhere_by_header, elsewhere_by_header),
            (IN_JAPAN, "XX", unknown_by_header, Ok(())),
            (ABROAD, "XX", unknown_by_header, elsewhere_by_database),
            (NOT_LISTED, "JP", unknown_by_database, Ok(())),
            (NOT_LISTED, "US", elsewhere_by_header, elsewhere_by_header),
            (NOT_LISTED, "XX", unknown_by_header, Ok(())),
        ] {
            assert_eq!(
                check(&strict, address, true, &[country]),
                expected,
                "{address} {country}"
            );
            assert_eq!(
                check(&lenient, address, true, &[country]),
                expected_if_lenient,
                "{address} {country}"
            );
        }
    }

    #[test]
    fn 判定した国は拒否時にも返し_両方から得られればデータベース側を採用する() {
        let (rules, _dir) = with_database(HEADER, UnknownCountry::Allow);
        for (address, in_header, expected) in [
            (IN_JAPAN, "JP", Some("JP")),
            (IN_JAPAN, "US", Some("US")),
            (IN_JAPAN, "XX", Some("JP")),
            (ABROAD, "JP", Some("US")),
            (ABROAD, "XX", Some("US")),
            (NOT_LISTED, "JP", Some("JP")),
            (NOT_LISTED, "XX", None),
        ] {
            let checked = check_with_country(&rules, address, true, &[in_header]);
            assert_eq!(
                checked.country,
                expected.map(country),
                "{address} {in_header}"
            );
        }
    }

    #[test]
    fn 拒否件数を理由ごとに集計する() {
        let rules = by_header(UnknownCountry::Deny);
        let source = IN_JAPAN.parse::<IpAddr>().unwrap().into();
        for _ in 0..5 {
            rules.report(CountryRefusal::HeaderSaysElsewhere, source);
        }
        rules.report(CountryRefusal::HeaderDoesNotTell, source);
        let later = Instant::now() + REPORT_SAME_EVENT_EVERY + Duration::from_secs(1);
        let mut refusals = rules.refusals.lock().unwrap();
        assert_eq!(
            refusals.due(CountryRefusal::HeaderSaysElsewhere, later),
            Some(4)
        );
        assert_eq!(
            refusals.due(CountryRefusal::HeaderDoesNotTell, later),
            Some(0)
        );
    }
}
