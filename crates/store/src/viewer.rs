use std::sync::Arc;

use sabotenic_proto::{EventView, Filter, Pubkey, TagFilter, hex};

use crate::record::Record;

const PUBKEY_TAG: u8 = b'p';
const GROUP_TAG: u8 = b'h';
const IDENTIFIER_TAG: u8 = b'd';

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Readers {
    Author,
    AuthorAndTagged,
}

pub trait GroupRules: std::fmt::Debug + Send + Sync {
    fn can_read(&self, readers: &[Pubkey], kind: u16, author: &Pubkey, tag: (u8, &[u8])) -> bool;

    fn visibility(&self, readers: &[Pubkey], kinds: Option<&[u16]>, tag: (u8, &[u8]))
    -> Visibility;
}

#[derive(Debug, Clone, Default)]
pub struct ReadRules {
    by_kind: Arc<[(u16, Readers)]>,
    groups: Option<Arc<dyn GroupRules>>,
}

impl ReadRules {
    pub fn new(rules: impl IntoIterator<Item = (u16, Readers)>) -> Self {
        let mut rules: Vec<_> = rules.into_iter().collect();
        rules.sort_unstable();
        rules.dedup_by_key(|(kind, _)| *kind);
        Self {
            by_kind: rules.into(),
            groups: None,
        }
    }

    pub fn with_groups(self, groups: Arc<dyn GroupRules>) -> Self {
        Self {
            groups: Some(groups),
            ..self
        }
    }

    pub fn is_empty(&self) -> bool {
        self.by_kind.is_empty() && self.groups.is_none()
    }

    pub fn readers_of(&self, kind: u16) -> Option<Readers> {
        let rules = &self.by_kind;
        let found = rules.binary_search_by_key(&kind, |(kind, _)| *kind);
        found.ok().and_then(|at| rules.get(at)).map(|rule| rule.1)
    }

    pub fn may_restrict(&self, event: &impl EventView) -> bool {
        self.readers_of(event.kind()).is_some()
            || self.groups.is_some() && event.indexed_tags().any(|(name, _)| names_a_group(name))
    }

    fn apply_to(&self, range: Range<'_>, readers: Readers) -> bool {
        let includes = |kind| range.kinds.is_none_or(|kinds| kinds.contains(kind));
        self.by_kind
            .iter()
            .any(|(kind, of_kind)| *of_kind == readers && includes(kind))
    }

    fn leave_open(&self, range: Range<'_>) -> bool {
        let is_open = |kind: &u16| self.readers_of(*kind).is_none();
        range.kinds.is_none_or(|kinds| kinds.iter().any(is_open))
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Range<'a> {
    pub kinds: Option<&'a [u16]>,
    pub authors: Option<&'a [Pubkey]>,
    pub tags: &'a [TagFilter],
}

impl<'a> Range<'a> {
    pub fn of(filter: &'a Filter) -> Self {
        Self {
            kinds: filter.kinds.as_deref(),
            authors: filter.authors.as_deref(),
            tags: &filter.tags,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Visibility {
    Full,
    Partial,
    Hidden,
}

#[derive(Debug, Clone, Default)]
pub struct Viewer {
    rules: ReadRules,
    sorted_pubkeys: Arc<[Pubkey]>,
}

impl Viewer {
    pub fn new(rules: ReadRules, pubkeys: &[Pubkey]) -> Self {
        let mut pubkeys = pubkeys.to_vec();
        pubkeys.sort_unstable();
        pubkeys.dedup();
        Self {
            rules,
            sorted_pubkeys: pubkeys.into(),
        }
    }

    pub fn memory_usage(&self) -> usize {
        size_of_val(&*self.sorted_pubkeys)
    }

    pub fn is_anonymous(&self) -> bool {
        self.sorted_pubkeys.is_empty()
    }

    pub fn restricts(&self, kind: u16) -> bool {
        self.rules.readers_of(kind).is_some() || self.rules.groups.is_some()
    }

    pub fn can_read(&self, event: &impl EventView) -> bool {
        self.can_read_kind(event) && self.can_read_groups_of(event)
    }

    fn can_read_groups_of(&self, event: &impl EventView) -> bool {
        let Some(groups) = &self.rules.groups else {
            return true;
        };
        let (kind, author) = (event.kind(), event.pubkey());
        event
            .indexed_tags()
            .filter(|(name, _)| names_a_group(*name))
            .all(|tag| groups.can_read(&self.sorted_pubkeys, kind, author, tag))
    }

    fn can_read_kind(&self, event: &impl EventView) -> bool {
        let Some(readers) = self.rules.readers_of(event.kind()) else {
            return true;
        };
        self.is_own(event.pubkey())
            || readers == Readers::AuthorAndTagged
                && event
                    .indexed_tags()
                    .any(|(name, value)| name == PUBKEY_TAG && self.is_own_hex(value))
    }

    pub fn visibility_of(&self, filter: &Filter) -> Visibility {
        self.visibility_in(Range::of(filter))
    }

    pub(crate) fn may_be_denied_in(&self, range: Range<'_>) -> bool {
        self.visibility_in(range) != Visibility::Full
    }

    pub(crate) fn must_be_asked_in(&self, range: Range<'_>) -> bool {
        self.rules.groups.is_some() || self.may_be_denied_in(range)
    }

    fn visibility_in(&self, range: Range<'_>) -> Visibility {
        let by_kind = self.visibility_by_kind(range);
        let Some(groups) = &self.rules.groups else {
            return by_kind;
        };
        match (by_kind, self.visibility_by_group(groups.as_ref(), range)) {
            (Visibility::Hidden, _) | (_, Visibility::Hidden) => Visibility::Hidden,
            (Visibility::Full, Visibility::Full) => Visibility::Full,
            _ => Visibility::Partial,
        }
    }

    fn visibility_by_group(&self, groups: &dyn GroupRules, range: Range<'_>) -> Visibility {
        let named = |name| range.tags.iter().find(|tag| tag.name == name);
        let Some(tag) = named(GROUP_TAG).or_else(|| named(IDENTIFIER_TAG)) else {
            return Visibility::Partial;
        };
        let of_value = |value: &Vec<u8>| {
            groups.visibility(&self.sorted_pubkeys, range.kinds, (tag.name, value))
        };
        tag.values
            .iter()
            .map(of_value)
            .reduce(combined)
            .unwrap_or(Visibility::Partial)
    }

    fn visibility_by_kind(&self, range: Range<'_>) -> Visibility {
        let under = |readers| {
            let applies = self.rules.apply_to(range, readers);
            applies.then(|| self.visibility_under(readers, range))
        };
        let parts = [
            (self.rules.leave_open(range)).then_some(Visibility::Full),
            under(Readers::Author),
            under(Readers::AuthorAndTagged),
        ];
        let whole = parts.into_iter().flatten().reduce(combined);
        whole.unwrap_or(Visibility::Full)
    }

    fn visibility_under(&self, readers: Readers, range: Range<'_>) -> Visibility {
        if self.is_anonymous() {
            return Visibility::Hidden;
        }
        let is_own = |author| self.is_own(author);
        let authors = range.authors;
        let has_only_own_authors = || authors.is_some_and(|all| all.iter().all(is_own));
        let has_no_own_author = || authors.is_some_and(|all| !all.iter().any(is_own));
        let has_only_own_tags = || {
            let is_own = |value: &Vec<u8>| self.is_own_hex(value);
            let mut tags = range.tags.iter();
            tags.any(|tag| tag.name == PUBKEY_TAG && tag.values.iter().all(is_own))
        };
        match readers {
            _ if has_only_own_authors() => Visibility::Full,
            Readers::AuthorAndTagged if has_only_own_tags() => Visibility::Full,
            Readers::Author if has_no_own_author() => Visibility::Hidden,
            _ => Visibility::Partial,
        }
    }

    fn is_own(&self, pubkey: &Pubkey) -> bool {
        self.sorted_pubkeys.binary_search(pubkey).is_ok()
    }

    fn is_own_hex(&self, value: &[u8]) -> bool {
        hex::decode(value).is_some_and(|pubkey| self.is_own(&pubkey))
    }

    pub(crate) fn comparisons(&self, rec: &Record<'_>) -> usize {
        let of_groups = match self.rules.groups {
            Some(_) => rec.tag_count(),
            None => 0,
        };
        of_groups.saturating_add(self.comparisons_by_kind(rec))
    }

    fn comparisons_by_kind(&self, rec: &Record<'_>) -> usize {
        match self.rules.readers_of(rec.kind()) {
            None => 0,
            Some(Readers::Author) => 1,
            Some(Readers::AuthorAndTagged) => {
                let pubkeys = self.sorted_pubkeys.len();
                let per_tag = 1 + pubkeys.checked_ilog2().unwrap_or(0) as usize;
                rec.tag_count().saturating_mul(per_tag).saturating_add(1)
            }
        }
    }
}

fn names_a_group(tag: u8) -> bool {
    matches!(tag, GROUP_TAG | IDENTIFIER_TAG)
}

fn combined(a: Visibility, b: Visibility) -> Visibility {
    if a == b { a } else { Visibility::Partial }
}

#[cfg(test)]
mod tests {
    use sabotenic_proto::Event;

    use super::*;

    const OWN: Pubkey = [0xab; 32];
    const OTHER: Pubkey = [2; 32];
    const THIRD: Pubkey = [3; 32];

    fn rules() -> ReadRules {
        ReadRules::new([
            (30078, Readers::Author),
            (4, Readers::AuthorAndTagged),
            (78, Readers::Author),
            (1059, Readers::AuthorAndTagged),
        ])
    }

    fn event(kind: u16, pubkey: Pubkey, tags: &[(&str, String)]) -> Event {
        Event {
            id: [9; 32],
            pubkey,
            created_at: 1,
            kind,
            tags: tags
                .iter()
                .map(|(name, value)| vec![(*name).to_owned(), value.clone()])
                .collect(),
            content: String::new(),
            sig: [0; 64],
        }
    }

    fn filter(kinds: Option<&[u16]>, authors: Option<&[Pubkey]>, tagged: &[&[Pubkey]]) -> Filter {
        let condition = |pubkeys: &&[Pubkey]| TagFilter {
            name: PUBKEY_TAG,
            values: pubkeys
                .iter()
                .map(|pubkey| hex::encode(pubkey).into_bytes())
                .collect(),
        };
        Filter {
            kinds: kinds.map(<[u16]>::to_vec),
            authors: authors.map(<[Pubkey]>::to_vec),
            tags: tagged.iter().map(condition).collect(),
            ..Filter::default()
        }
    }

    #[test]
    fn 同じ_kind_に規則が重なったら_狭い方に従う() {
        for order in [
            [Readers::Author, Readers::AuthorAndTagged],
            [Readers::AuthorAndTagged, Readers::Author],
        ] {
            let rules = ReadRules::new(order.map(|readers| (78, readers)));
            assert_eq!(rules.readers_of(78), Some(Readers::Author));
            assert_eq!(rules.readers_of(77), None);
            assert!(!rules.is_empty());
        }
        assert!(ReadRules::default().is_empty());
    }

    #[test]
    fn 署名者か_規則によっては_p_タグの宛先だけが読める() {
        let to_own = [("p", hex::encode(&THIRD)), ("p", hex::encode(&OWN))];
        let to_other = [
            ("e", hex::encode(&OWN)),
            ("P", hex::encode(&OWN)),
            ("p", hex::encode(&OWN).to_uppercase()),
            ("p", hex::encode(&OWN)[..62].to_owned()),
            ("p", String::new()),
        ];
        let viewer = Viewer::new(rules(), &[OWN]);
        let anonymous = Viewer::new(rules(), &[]);
        let reads = |kind, pubkey, tags: &[(&str, String)]| {
            let event = event(kind, pubkey, tags);
            assert!(!anonymous.can_read(&event) || kind == 1);
            assert!(Viewer::default().can_read(&event));
            viewer.can_read(&event)
        };
        for kind in [4, 1059] {
            assert!(reads(kind, OWN, &[]));
            assert!(reads(kind, OTHER, &to_own));
            assert!(!reads(kind, OTHER, &to_other));
        }
        for kind in [78, 30078] {
            assert!(reads(kind, OWN, &[]));
            assert!(!reads(kind, OTHER, &to_own));
        }
        assert!(reads(1, OTHER, &[]));
        let both = Viewer::new(rules(), &[OTHER, OWN, OTHER]);
        assert!(both.can_read(&event(78, OWN, &[])) && both.can_read(&event(78, OTHER, &[])));
    }

    #[test]
    fn フィルターだけから_読める範囲を判定する() {
        use Visibility::{Full, Hidden, Partial};
        let own: Option<&[Pubkey]> = Some(&[OWN]);
        let other: Option<&[Pubkey]> = Some(&[OTHER, THIRD]);
        let mixed: Option<&[Pubkey]> = Some(&[OTHER, OWN]);
        let cases = [
            (filter(None, None, &[]), Partial, Partial),
            (filter(Some(&[1]), None, &[]), Full, Full),
            (filter(Some(&[]), None, &[]), Full, Full),
            (filter(Some(&[1, 4]), None, &[]), Partial, Partial),
            (filter(Some(&[4, 78]), None, &[]), Hidden, Partial),
            (filter(Some(&[78]), own, &[]), Hidden, Full),
            (filter(Some(&[78, 30078]), other, &[]), Hidden, Hidden),
            (filter(Some(&[78]), mixed, &[]), Hidden, Partial),
            (filter(Some(&[1, 78]), other, &[]), Partial, Partial),
            (filter(Some(&[78]), None, &[&[OWN]]), Hidden, Partial),
            (filter(None, own, &[]), Partial, Full),
            (filter(None, other, &[]), Partial, Partial),
            (filter(Some(&[1059]), None, &[&[OWN]]), Hidden, Full),
            (
                filter(Some(&[1059]), None, &[&[OWN, OTHER]]),
                Hidden,
                Partial,
            ),
            (filter(Some(&[4]), None, &[&[OTHER], &[OWN]]), Hidden, Full),
            (filter(Some(&[4]), other, &[&[THIRD]]), Hidden, Partial),
            (filter(None, None, &[&[OWN]]), Partial, Partial),
        ];
        let viewer = Viewer::new(rules(), &[OWN]);
        let anonymous = Viewer::new(rules(), &[]);
        assert!(anonymous.is_anonymous() && !viewer.is_anonymous());
        for (filter, for_anonymous, for_viewer) in cases {
            assert_eq!(
                anonymous.visibility_of(&filter),
                for_anonymous,
                "{filter:?}"
            );
            assert_eq!(viewer.visibility_of(&filter), for_viewer, "{filter:?}");
            assert_eq!(Viewer::default().visibility_of(&filter), Full);
        }
    }
}
