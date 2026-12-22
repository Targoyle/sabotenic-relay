use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Debug, Clone, Default)]
pub struct MemoryTotal(Arc<AtomicUsize>);

impl MemoryTotal {
    pub fn used(&self) -> usize {
        self.0.load(Ordering::Relaxed)
    }

    pub fn share(&self) -> MemoryShare {
        MemoryShare {
            total: self.clone(),
            bytes: 0,
        }
    }

    pub fn share_of(&self, bytes: usize) -> MemoryShare {
        let mut share = self.share();
        share.set(bytes);
        share
    }
}

#[derive(Debug)]
pub struct MemoryShare {
    total: MemoryTotal,
    bytes: usize,
}

impl MemoryShare {
    pub fn set(&mut self, bytes: usize) {
        let MemoryTotal(total) = &self.total;
        if bytes > self.bytes {
            total.fetch_add(bytes - self.bytes, Ordering::Relaxed);
        } else if bytes < self.bytes {
            total.fetch_sub(self.bytes - bytes, Ordering::Relaxed);
        }
        self.bytes = bytes;
    }
}

impl Drop for MemoryShare {
    fn drop(&mut self) {
        self.set(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 合計は_それぞれの今の量の和になり_手放した分だけ戻る() {
        let total = MemoryTotal::default();
        let mut first = total.share_of(100);
        let second = total.clone().share_of(30);
        assert_eq!(total.used(), 130);
        first.set(40);
        assert_eq!(total.used(), 70);
        first.set(50);
        assert_eq!(total.used(), 80);
        std::thread::spawn(move || drop(second)).join().unwrap();
        assert_eq!(total.used(), 50);
        drop(first);
        assert_eq!(total.used(), 0);
    }
}
