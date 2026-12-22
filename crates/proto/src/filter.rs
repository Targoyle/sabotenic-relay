//! フィルター（NIP-01 の `REQ` と `COUNT` の条件）。

use crate::event::{EventView, Id, Pubkey};

/// 1 つのフィルター。
///
/// 項目どうしは AND、項目の中の値どうしは OR。
/// `Some(空の配列)` は「どれにも一致しない」を表す。`None` は「条件なし」。
/// 保存と購読の索引がフィールドを直接読むので、フィールドの名前と型は変えない。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    pub ids: Option<Vec<Id>>,
    pub authors: Option<Vec<Pubkey>>,
    pub kinds: Option<Vec<u16>>,
    /// `#e` や `#p` などの条件。同じ名前は 1 つにまとめる。
    pub tags: Vec<TagFilter>,
    pub since: Option<u64>,
    pub until: Option<u64>,
    /// 保存済みのイベントを返す件数の上限。購読中の配信には効かない。
    pub limit: Option<u64>,
}

/// タグの条件 1 つ。`{"#e": ["..."]}` の `e` と値の配列にあたる。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagFilter {
    /// タグの名前（英字 1 文字）。
    pub name: u8,
    pub values: Vec<Vec<u8>>,
}

impl Filter {
    /// イベントがこのフィルターに一致するか。`limit` は見ない。
    pub fn matches<E: EventView + ?Sized>(&self, ev: &E) -> bool {
        if let Some(ids) = &self.ids
            && !ids.contains(ev.id())
        {
            return false;
        }
        if let Some(authors) = &self.authors
            && !authors.contains(ev.pubkey())
        {
            return false;
        }
        if let Some(kinds) = &self.kinds
            && !kinds.contains(&ev.kind())
        {
            return false;
        }
        let created_at = ev.created_at();
        if self.since.is_some_and(|since| created_at < since) {
            return false;
        }
        if self.until.is_some_and(|until| created_at > until) {
            return false;
        }
        self.tags.iter().all(|cond| {
            ev.indexed_tags()
                .any(|(name, value)| name == cond.name && cond.values.iter().any(|v| v == value))
        })
    }

    /// 決して一致しないフィルターか（どれかの項目が空の配列、または `since` が `until` より後）。
    pub fn is_empty_set(&self) -> bool {
        self.ids.as_ref().is_some_and(Vec::is_empty)
            || self.authors.as_ref().is_some_and(Vec::is_empty)
            || self.kinds.as_ref().is_some_and(Vec::is_empty)
            || self.tags.iter().any(|t| t.values.is_empty())
            || matches!((self.since, self.until), (Some(s), Some(u)) if s > u)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::Event;

    fn event() -> Event {
        Event {
            id: [1; 32],
            pubkey: [2; 32],
            created_at: 100,
            kind: 7,
            tags: vec![
                vec!["e".into(), "aa".into()],
                vec!["p".into(), "bb".into()],
                vec!["p".into(), "cc".into()],
            ],
            content: String::new(),
            sig: [0; 64],
        }
    }

    fn tag(name: u8, values: &[&str]) -> TagFilter {
        TagFilter {
            name,
            values: values.iter().map(|v| v.as_bytes().to_vec()).collect(),
        }
    }

    #[test]
    fn 条件が無ければ何にでも一致する() {
        assert!(Filter::default().matches(&event()));
    }

    #[test]
    fn 項目ごとの一致() {
        let ev = event();
        let f = |f: Filter| f.matches(&ev);
        assert!(f(Filter {
            ids: Some(vec![[9; 32], [1; 32]]),
            ..Default::default()
        }));
        assert!(!f(Filter {
            ids: Some(vec![[9; 32]]),
            ..Default::default()
        }));
        assert!(f(Filter {
            authors: Some(vec![[2; 32]]),
            ..Default::default()
        }));
        assert!(!f(Filter {
            authors: Some(vec![[1; 32]]),
            ..Default::default()
        }));
        assert!(f(Filter {
            kinds: Some(vec![1, 7]),
            ..Default::default()
        }));
        assert!(!f(Filter {
            kinds: Some(vec![1]),
            ..Default::default()
        }));
    }

    #[test]
    fn since_と_until_は両端を含む() {
        let ev = event();
        let f = |since, until| {
            Filter {
                since,
                until,
                ..Default::default()
            }
            .matches(&ev)
        };
        assert!(f(Some(100), None));
        assert!(!f(Some(101), None));
        assert!(f(None, Some(100)));
        assert!(!f(None, Some(99)));
        assert!(f(Some(100), Some(100)));
    }

    #[test]
    fn タグは名前ごとに_and_値どうしは_or() {
        let ev = event();
        let f = |tags: Vec<TagFilter>| {
            Filter {
                tags,
                ..Default::default()
            }
            .matches(&ev)
        };
        assert!(f(vec![tag(b'p', &["zz", "cc"])]));
        assert!(f(vec![tag(b'p', &["bb"]), tag(b'e', &["aa"])]));
        assert!(!f(vec![tag(b'p', &["bb"]), tag(b'e', &["zz"])]));
        assert!(!f(vec![tag(b't', &["aa"])]));
        // 名前の大文字と小文字は区別する。
        assert!(!f(vec![tag(b'P', &["bb"])]));
    }

    #[test]
    fn 空の配列はどれにも一致しない() {
        let ev = event();
        let empty = [
            Filter {
                ids: Some(vec![]),
                ..Default::default()
            },
            Filter {
                authors: Some(vec![]),
                ..Default::default()
            },
            Filter {
                kinds: Some(vec![]),
                ..Default::default()
            },
            Filter {
                tags: vec![tag(b'p', &[])],
                ..Default::default()
            },
        ];
        for f in empty {
            assert!(f.is_empty_set());
            assert!(!f.matches(&ev));
        }
        assert!(
            Filter {
                since: Some(2),
                until: Some(1),
                ..Default::default()
            }
            .is_empty_set()
        );
        assert!(!Filter::default().is_empty_set());
    }
}
