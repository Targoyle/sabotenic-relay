use std::collections::HashMap;
use std::fmt::Write;

use super::folder::SegmentName;

pub const INSPECT_AFTER_SECS: u64 = 20 * 60 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Inspection {
    pub began_at: u64,
    pub removed_so_far: u64,
}

impl Inspection {
    fn is_recent(self, now: u64) -> bool {
        (now.checked_sub(self.began_at)).is_some_and(|elapsed| elapsed < INSPECT_AFTER_SECS)
    }
}

#[derive(Debug, Default)]
pub struct Inspections {
    by_name: HashMap<SegmentName, Inspection>,
    has_unsaved: bool,
}

impl Inspections {
    pub fn parse(text: &str) -> Self {
        Self {
            by_name: text.lines().filter_map(parse_line).collect(),
            has_unsaved: false,
        }
    }

    pub fn has_unsaved(&self) -> bool {
        self.has_unsaved
    }

    pub fn mark_saved(&mut self) {
        self.has_unsaved = false;
    }

    pub fn record(&mut self, name: SegmentName, inspection: Inspection) {
        self.by_name.insert(name, inspection);
        self.has_unsaved = true;
    }

    pub fn keep_only(&mut self, is_used: impl Fn(&SegmentName) -> bool) {
        self.by_name.retain(|name, _| is_used(name));
    }

    pub fn is_due(&self, name: &SegmentName, now: u64) -> bool {
        !(self.by_name.get(name)).is_some_and(|last| last.is_recent(now))
    }

    pub fn skip_if_nothing_was_removed(&mut self, name: &SegmentName, current: Inspection) -> bool {
        let last = self.by_name.get(name);
        let can_skip = last.is_some_and(|last| last.removed_so_far == current.removed_so_far);
        if can_skip {
            self.record(name.clone(), current);
        }
        can_skip
    }

    pub fn last_began_at(&self, name: &SegmentName) -> Option<u64> {
        self.by_name.get(name).map(|last| last.began_at)
    }

    pub fn to_text(&self) -> String {
        let mut oldest_first: Vec<_> = self.by_name.iter().collect();
        oldest_first.sort_unstable_by_key(|(name, _)| (name.serials.start, name.revision));
        let mut text = String::new();
        for (name, inspection) in oldest_first {
            let Inspection {
                began_at,
                removed_so_far,
            } = inspection;
            let _ = writeln!(text, "{name} {began_at} {removed_so_far}");
        }
        text
    }
}

fn parse_line(line: &str) -> Option<(SegmentName, Inspection)> {
    let mut words = line.split(' ');
    let name = SegmentName::parse(words.next()?)?;
    let inspection = Inspection {
        began_at: words.next()?.parse().ok()?,
        removed_so_far: words.next()?.parse().ok()?,
    };
    words.next().is_none().then_some((name, inspection))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_000_000;

    fn inspection(began_at: u64, removed_so_far: u64) -> Inspection {
        Inspection {
            began_at,
            removed_so_far,
        }
    }

    #[test]
    fn 検査が必要になるのは_記録が無いか_規定の時間が過ぎたか_記録が未来のとき() {
        let name = SegmentName::first(1..5);
        let mut inspections = Inspections::default();
        assert!(inspections.is_due(&name, NOW));
        inspections.record(name.clone(), inspection(NOW, 0));
        assert!(!inspections.is_due(&name, NOW));
        assert!(!inspections.is_due(&name, NOW + INSPECT_AFTER_SECS - 1));
        assert!(inspections.is_due(&name, NOW + INSPECT_AFTER_SECS));
        assert!(inspections.is_due(&name, NOW - 1));
        assert!(inspections.is_due(&name.next_revision(), NOW));
    }

    #[test]
    fn 実削除の累計が変わっていないときだけ_読まずに検査済みにする() {
        let name = SegmentName::first(1..5);
        let mut inspections = Inspections::default();
        assert!(!inspections.skip_if_nothing_was_removed(&name, inspection(NOW, 3)));
        inspections.record(name.clone(), inspection(NOW, 3));
        let later = NOW + INSPECT_AFTER_SECS;
        assert!(!inspections.skip_if_nothing_was_removed(&name, inspection(later, 4)));
        assert_eq!(inspections.last_began_at(&name), Some(NOW));
        assert!(inspections.skip_if_nothing_was_removed(&name, inspection(later, 3)));
        assert_eq!(inspections.last_began_at(&name), Some(later));
    }

    #[test]
    fn 保存した記録は読み戻せて_読めない行は記録なしとして扱う() {
        let names = [
            SegmentName::first(1..5),
            SegmentName::first(5..9).next_revision(),
        ];
        let mut inspections = Inspections::default();
        for (n, name) in (0..).zip(&names) {
            inspections.record(name.clone(), inspection(NOW + n, n));
        }
        assert!(inspections.has_unsaved());
        inspections.mark_saved();
        let text = inspections.to_text();
        let read = Inspections::parse(&text);
        assert_eq!(read.by_name, inspections.by_name);
        assert!(!read.has_unsaved());

        for cut_at in 0..text.len() {
            let cut = Inspections::parse(&text[..cut_at]);
            for (name, found) in &cut.by_name {
                let whole = inspections.by_name[name];
                assert_eq!(found.began_at, whole.began_at, "{cut_at}");
                assert!(found.removed_so_far <= whole.removed_so_far, "{cut_at}");
            }
        }
        let name = &names[0];
        for broken in [
            "",
            "\n",
            "\0\0\0\0",
            "1-5.segment 1 2",
            &format!("{name}"),
            &format!("{name} 1"),
            &format!("{name} 1 2 3"),
            &format!("{name} -1 2"),
            &format!("{name} 99999999999999999999 2"),
        ] {
            assert!(Inspections::parse(broken).by_name.is_empty(), "{broken}");
        }
    }

    #[test]
    fn 使っていないセグメントの記録は_書き出す前に除ける() {
        let (used, unused) = (SegmentName::first(1..5), SegmentName::first(5..9));
        let mut inspections = Inspections::default();
        for name in [&used, &unused] {
            inspections.record(name.clone(), inspection(NOW, 0));
        }
        inspections.keep_only(|name| *name == used);
        assert_eq!(inspections.to_text(), format!("{used} {NOW} 0\n"));
    }
}
