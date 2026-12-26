use std::collections::{BTreeSet, HashMap};
use std::time::Duration;

use sabotenic_proto::Pubkey;

#[derive(Debug)]
pub struct Remembered {
    max: usize,
    ask_again_at: HashMap<Pubkey, Duration>,
    in_order: BTreeSet<(Duration, Pubkey)>,
}

impl Remembered {
    pub fn new(max: usize) -> Self {
        Self {
            max: max.max(1),
            ask_again_at: HashMap::new(),
            in_order: BTreeSet::new(),
        }
    }

    pub fn is_settled(&self, now: Duration, pubkey: &Pubkey) -> bool {
        self.ask_again_at.get(pubkey).is_some_and(|at| now < *at)
    }

    pub fn remember(&mut self, now: Duration, pubkey: Pubkey, ask_again_at: Duration) {
        self.forget(&pubkey);
        self.forget_past(now);
        while self.ask_again_at.len() >= self.max && self.forget_first() {}
        self.ask_again_at.insert(pubkey, ask_again_at);
        self.in_order.insert((ask_again_at, pubkey));
    }

    fn forget(&mut self, pubkey: &Pubkey) {
        if let Some(at) = self.ask_again_at.remove(pubkey) {
            self.in_order.remove(&(at, *pubkey));
        }
    }

    fn forget_past(&mut self, now: Duration) {
        while self.in_order.first().is_some_and(|(at, _)| *at <= now) {
            self.forget_first();
        }
    }

    fn forget_first(&mut self) -> bool {
        let first = self.in_order.pop_first();
        if let Some((_, pubkey)) = &first {
            self.ask_again_at.remove(pubkey);
        }
        first.is_some()
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        assert_eq!(self.ask_again_at.len(), self.in_order.len());
        self.ask_again_at.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn secs(secs: u64) -> Duration {
        Duration::from_secs(secs)
    }

    #[test]
    fn 記録した時刻が来るまでは_問い合わせ済みとして扱う() {
        let mut remembered = Remembered::new(10);
        remembered.remember(secs(0), [1; 32], secs(5));
        assert!(remembered.is_settled(secs(4), &[1; 32]));
        assert!(!remembered.is_settled(secs(5), &[1; 32]));
        assert!(!remembered.is_settled(secs(4), &[2; 32]));
        remembered.remember(secs(1), [1; 32], secs(3));
        assert!(!remembered.is_settled(secs(3), &[1; 32]));
        assert_eq!(remembered.len(), 1);
    }

    #[test]
    fn 上限に達したら_期限の近い記録から忘れる() {
        let mut remembered = Remembered::new(3);
        for (key, at) in [(1, 30), (2, 10), (3, 20), (4, 40)] {
            remembered.remember(secs(0), [key; 32], secs(at));
            assert!(remembered.len() <= 3);
        }
        let settled = [1, 2, 3, 4].map(|key| remembered.is_settled(secs(0), &[key; 32]));
        assert_eq!(settled, [true, false, true, true]);
    }

    #[test]
    fn 期限を過ぎた記録は_次の記録のときに消える() {
        let mut remembered = Remembered::new(10);
        for key in 0..5 {
            remembered.remember(secs(0), [key; 32], secs(u64::from(key) + 1));
        }
        remembered.remember(secs(3), [9; 32], secs(100));
        assert_eq!(remembered.len(), 3);
    }
}
