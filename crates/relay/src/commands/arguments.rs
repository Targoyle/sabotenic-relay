use std::ffi::OsString;
use std::path::PathBuf;
use std::vec::IntoIter;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UsageError {
    #[error("unknown argument: {0}")]
    Unknown(String),
    #[error("{0} requires a value")]
    NoValue(String),
    #[error("invalid value for {option}: {value}")]
    InvalidValue { option: String, value: String },
    #[error("{0} requires {1}")]
    Requires(&'static str, &'static str),
}

#[derive(Debug)]
pub struct Arguments(IntoIter<OsString>);

impl Arguments {
    pub fn new(args: Vec<OsString>) -> Self {
        Self(args.into_iter())
    }

    pub fn next_option(&mut self) -> Result<Option<String>, UsageError> {
        let option = self.0.next().map(OsString::into_string).transpose();
        option.map_err(|option| UsageError::Unknown(option.to_string_lossy().into_owned()))
    }

    fn value(&mut self, option: &str) -> Result<OsString, UsageError> {
        let value = self.0.next();
        value.ok_or_else(|| UsageError::NoValue(option.to_owned()))
    }

    pub fn path(&mut self, option: &str) -> Result<PathBuf, UsageError> {
        self.value(option).map(PathBuf::from)
    }

    pub fn parsed<T>(
        &mut self,
        option: &str,
        parse: impl FnOnce(&str) -> Option<T>,
    ) -> Result<T, UsageError> {
        let value = self.value(option)?;
        let parsed = value.to_str().and_then(parse);
        parsed.ok_or_else(|| UsageError::InvalidValue {
            option: option.to_owned(),
            value: value.to_string_lossy().into_owned(),
        })
    }

    pub fn list<T: Ord>(
        &mut self,
        option: &str,
        parse: impl Fn(&str) -> Option<T>,
    ) -> Result<Vec<T>, UsageError> {
        self.parsed(option, |values| {
            let mut values: Vec<T> = values.split(',').map(parse).collect::<Option<_>>()?;
            values.sort_unstable();
            values.dedup();
            Some(values)
        })
    }
}

pub fn parse_number<T: std::str::FromStr>(text: &str) -> Option<T> {
    let is_decimal = text.bytes().all(|byte| byte.is_ascii_digit());
    is_decimal.then(|| text.parse().ok()).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(args: &[&str]) -> Arguments {
        Arguments::new(args.iter().map(OsString::from).collect())
    }

    #[test]
    fn 一覧は昇順に並べて重複を除く() {
        let list = |text| arguments(&[text]).list("--kinds", parse_number::<u16>);
        assert_eq!(list("7,1,7,0"), Ok(vec![0, 1, 7]));
        assert_eq!(list("65535"), Ok(vec![65535]));
        for invalid in ["", "1,", "65536", "+1", "1 ", "x"] {
            let expected = UsageError::InvalidValue {
                option: "--kinds".to_owned(),
                value: invalid.to_owned(),
            };
            assert_eq!(list(invalid), Err(expected));
        }
    }

    #[test]
    fn 値が無い引数はエラーになる() {
        let mut args = arguments(&["--config"]);
        let option = args.next_option().unwrap().unwrap();
        assert_eq!(
            args.path(&option),
            Err(UsageError::NoValue("--config".to_owned()))
        );
        assert_eq!(args.next_option(), Ok(None));
    }
}
