use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Debug, Clone)]
pub struct SourceLoad {
    used: Arc<AtomicUsize>,
    max: usize,
}

impl SourceLoad {
    pub fn with_limit(max: usize) -> Self {
        Self {
            used: Arc::default(),
            max: if max == 0 { usize::MAX } else { max },
        }
    }

    #[cfg(test)]
    pub fn used(&self) -> usize {
        self.used.load(Ordering::Relaxed)
    }

    fn try_add(&self, amount: usize) -> bool {
        let with_amount = |used: usize| used.checked_add(amount).filter(|sum| *sum <= self.max);
        self.used
            .try_update(Ordering::Relaxed, Ordering::Relaxed, with_amount)
            .is_ok()
    }
}

#[derive(Debug)]
pub struct ConnectionLoad {
    used: usize,
    source: SourceLoad,
}

impl ConnectionLoad {
    pub fn new(source: SourceLoad) -> Self {
        Self { used: 0, source }
    }

    pub fn used(&self) -> usize {
        self.used
    }

    #[must_use]
    pub fn try_add(&mut self, amount: usize) -> bool {
        let is_within_limit = self.source.try_add(amount);
        if is_within_limit {
            self.used += amount;
        }
        is_within_limit
    }

    pub fn give_back(&mut self, amount: usize) {
        let returned = amount.min(self.used);
        self.used -= returned;
        self.source.used.fetch_sub(returned, Ordering::Relaxed);
    }

    pub fn give_back_everything(&mut self) {
        self.give_back(self.used);
    }
}

impl Drop for ConnectionLoad {
    fn drop(&mut self) {
        self.give_back_everything();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 接続元の合計が上限を超える分は受けず_受けなかった分は数えない() {
        let source = SourceLoad::with_limit(10);
        let mut first = ConnectionLoad::new(source.clone());
        let mut second = ConnectionLoad::new(source.clone());
        assert!(first.try_add(6));
        assert!(!second.try_add(5));
        assert!(second.try_add(4));
        assert!(!first.try_add(1));
        assert!(!first.try_add(usize::MAX));
        assert_eq!((first.used(), second.used(), source.used()), (6, 4, 10));
        first.give_back(2);
        assert!(second.try_add(2));
        assert_eq!((first.used(), second.used(), source.used()), (4, 6, 10));
    }

    #[test]
    fn 二重に戻しても_捨てても_ほかの接続の分は減らない() {
        let source = SourceLoad::with_limit(10);
        let mut staying = ConnectionLoad::new(source.clone());
        assert!(staying.try_add(3));
        let mut leaving = ConnectionLoad::new(source.clone());
        assert!(leaving.try_add(7));
        leaving.give_back_everything();
        leaving.give_back(7);
        assert_eq!(source.used(), 3);
        assert!(leaving.try_add(5));
        drop(leaving);
        assert_eq!(source.used(), 3);
    }

    #[test]
    fn 上限が_0_なら制限しない() {
        let mut load = ConnectionLoad::new(SourceLoad::with_limit(0));
        assert!(load.try_add(usize::MAX));
        assert!(!load.try_add(1));
        load.give_back_everything();
        assert!(load.try_add(1));
    }

    #[test]
    fn 複数のスレッドから足しても上限を超えず_全部戻れば_0_になる() {
        const MAX: usize = 100;
        let source = SourceLoad::with_limit(MAX);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    let mut load = ConnectionLoad::new(source.clone());
                    for round in 0..10_000 {
                        if load.try_add(30) {
                            assert!(source.used() <= MAX);
                        } else if round % 2 == 0 {
                            load.give_back_everything();
                        } else {
                            load.give_back(30);
                        }
                    }
                });
            }
        });
        assert_eq!(source.used(), 0);
    }
}
