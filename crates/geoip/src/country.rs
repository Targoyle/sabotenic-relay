use std::fmt::{self, Debug, Display, Formatter};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CountryCode([u8; 2]);

impl CountryCode {
    pub fn from_letters(letters: &[u8]) -> Option<Self> {
        let &[first, second] = letters else {
            return None;
        };
        let is_alphabetic = first.is_ascii_alphabetic() && second.is_ascii_alphabetic();
        is_alphabetic.then(|| Self([first.to_ascii_uppercase(), second.to_ascii_uppercase()]))
    }

    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).unwrap_or_default()
    }
}

impl Display for CountryCode {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Debug for CountryCode {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_tuple("CountryCode").field(&self.as_str()).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 英字_2_文字のみを受け付けて大文字に正規化する() {
        for text in ["JP", "jp", "Jp"] {
            let code = CountryCode::from_letters(text.as_bytes()).unwrap();
            assert_eq!(code.to_string(), "JP");
            assert_eq!(format!("{code:?}"), "CountryCode(\"JP\")");
        }
        for text in ["", "J", "JPN", "T1", "J ", "日", "\0\0"] {
            assert_eq!(CountryCode::from_letters(text.as_bytes()), None, "{text:?}");
        }
    }
}
