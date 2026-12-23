use std::cmp::Reverse;

use crate::{
    grams::{Gram, collect_term_grams},
    normalize::NormalizedText,
};

const MOST_GRAMS: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extension {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Query {
    terms: Vec<String>,
    extensions: Vec<Extension>,
}

impl Query {
    pub fn parse(search: &str) -> Self {
        let mut query = Self::default();
        let mut normalized = NormalizedText::default();
        for word in search.split_whitespace() {
            if let Some(extension) = parse_extension(word) {
                query.extensions.push(extension);
                continue;
            }
            normalized.set(word);
            if !normalized.as_str().is_empty() {
                query.terms.push(normalized.as_str().to_owned());
            }
        }
        query
            .terms
            .sort_unstable_by(|a, b| (Reverse(a.len()), a).cmp(&(Reverse(b.len()), b)));
        query.terms.dedup();
        query
    }

    pub fn terms(&self) -> &[String] {
        &self.terms
    }

    pub fn extensions(&self) -> &[Extension] {
        &self.extensions
    }

    pub fn matches(&self, text: &NormalizedText) -> bool {
        self.terms.iter().all(|term| text.as_str().contains(term))
    }

    pub(crate) fn grams(&self) -> Vec<Gram> {
        let mut grams = Vec::new();
        for term in &self.terms {
            collect_term_grams(term, &mut grams);
        }
        grams.sort_unstable();
        grams.dedup();
        if grams.len() <= MOST_GRAMS {
            return grams;
        }
        (0..MOST_GRAMS)
            .filter_map(|n| grams.get(n * grams.len() / MOST_GRAMS).copied())
            .collect()
    }
}

fn parse_extension(word: &str) -> Option<Extension> {
    let (key, value) = word.split_once(':')?;
    let is_key = key.starts_with(|c: char| c.is_ascii_alphabetic())
        && (key.bytes()).all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    let is_url = value.starts_with("//");
    (is_key && !value.is_empty() && !is_url).then(|| Extension {
        key: key.to_owned(),
        value: value.to_owned(),
    })
}
