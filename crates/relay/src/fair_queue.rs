use std::collections::{BTreeMap, HashMap};
use std::hash::Hash;

const FINISHES_KEPT_AT_LEAST: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Place {
    finish: u64,
    arrival: u64,
}

#[derive(Debug)]
pub struct FairQueue<K, T> {
    waiting: BTreeMap<Place, T>,
    last_finish: HashMap<K, u64>,
    served_until: u64,
    arrivals: u64,
}

impl<K, T> Default for FairQueue<K, T> {
    fn default() -> Self {
        Self {
            waiting: BTreeMap::new(),
            last_finish: HashMap::new(),
            served_until: 0,
            arrivals: 0,
        }
    }
}

impl<K: Eq + Hash, T> FairQueue<K, T> {
    pub fn len(&self) -> usize {
        self.waiting.len()
    }

    pub fn is_empty(&self) -> bool {
        self.waiting.is_empty()
    }

    pub fn push(&mut self, source: K, cost: usize, item: T) {
        self.forget_finished_sources();
        let cost = u64::try_from(cost).unwrap_or(u64::MAX).max(1);
        let served_until = self.served_until;
        let last_finish = self.last_finish.entry(source).or_insert(served_until);
        *last_finish = (*last_finish).max(served_until).saturating_add(cost);
        let place = Place {
            finish: *last_finish,
            arrival: self.arrivals,
        };
        self.arrivals += 1;
        self.waiting.insert(place, item);
    }

    pub fn iter(&self) -> impl Iterator<Item = &T> + Clone {
        self.waiting.values()
    }

    pub fn pop(&mut self) -> Option<T> {
        let (place, item) = self.waiting.pop_first()?;
        self.served_until = place.finish;
        if self.waiting.is_empty() {
            self.last_finish.clear();
            self.served_until = 0;
        }
        Some(item)
    }

    fn forget_finished_sources(&mut self) {
        let kept = FINISHES_KEPT_AT_LEAST + 2 * self.waiting.len();
        if self.last_finish.len() > kept {
            let served_until = self.served_until;
            self.last_finish.retain(|_, finish| *finish > served_until);
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn take_all<T>(queue: &mut FairQueue<u8, T>) -> Vec<T> {
        std::iter::from_fn(|| queue.pop()).collect()
    }

    #[test]
    fn 重い依頼が並んでいても_ほかの接続元の軽い依頼を先に取り出す() {
        let mut queue = FairQueue::default();
        for n in 0..5 {
            queue.push(1, 2000, format!("heavy {n}"));
        }
        assert_eq!(queue.pop().unwrap(), "heavy 0");
        queue.push(2, 10, "light 0".to_owned());
        queue.push(2, 10, "light 1".to_owned());
        assert_eq!(
            take_all(&mut queue),
            [
                "light 0", "light 1", "heavy 1", "heavy 2", "heavy 3", "heavy 4"
            ]
        );
    }

    #[test]
    fn 軽い依頼が続いても_重い依頼は同じ量を譲った後に取り出す() {
        let mut queue = FairQueue::default();
        queue.push(1, 100, usize::MAX);
        queue.push(2, 10, 0);
        let mut served = 0;
        while queue.pop() != Some(usize::MAX) {
            served += 1;
            queue.push(2, 10, served);
            assert!(served < 100);
        }
        assert!((9..=10).contains(&served), "{served}");
    }

    #[test]
    fn 取り出しが終わった接続元の記録を残し続けない() {
        let mut queue = FairQueue::default();
        queue.push(0, 1_000_000, 0);
        for source in 1..10_000 {
            queue.push(source, 1, source);
            assert_eq!(queue.pop(), Some(source));
            assert!(queue.last_finish.len() <= FINISHES_KEPT_AT_LEAST + 5);
        }
        assert_eq!(queue.pop(), Some(0));
        assert!(queue.last_finish.is_empty() && queue.is_empty());
    }

    proptest! {
        #[test]
        fn 同じ接続元の依頼は届いた順のまま_全件を取り出す(
            steps in prop::collection::vec(
                prop::option::weighted(0.7, (0u8..4, prop_oneof![0usize..5000, Just(usize::MAX)])),
                0..200,
            )
        ) {
            let mut queue = FairQueue::default();
            let (mut pushed, mut popped) = (Vec::new(), Vec::new());
            for (order, step) in steps.into_iter().enumerate() {
                match step {
                    Some((source, cost)) => {
                        queue.push(source, cost, (source, order));
                        pushed.push((source, order));
                    }
                    None => {
                        let first = queue.iter().next().copied();
                        let taken = queue.pop();
                        prop_assert_eq!(first, taken);
                        popped.extend(taken);
                    }
                }
                prop_assert_eq!(queue.len(), pushed.len() - popped.len());
            }
            popped.extend(take_all(&mut queue));
            for source in 0..4 {
                let of_source = |all: &[(u8, usize)]| -> Vec<usize> {
                    all.iter().filter(|(from, _)| *from == source).map(|(_, order)| *order).collect()
                };
                prop_assert_eq!(of_source(&popped), of_source(&pushed));
            }
        }
    }
}
