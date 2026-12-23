use std::collections::VecDeque;

use tokio::time::Instant;

use super::here;

const MAX_IDLE_CAPACITY: usize = 16;

#[derive(Debug, Default)]
pub struct AwaitedReceipts {
    events_received_at: VecDeque<Instant>,
}

impl AwaitedReceipts {
    pub fn expect(&mut self, event_received_at: Instant) {
        self.events_received_at.push_back(event_received_at);
    }

    pub fn arrive(&mut self) {
        if let Some(received_at) = self.events_received_at.pop_front() {
            here(|counts| counts.event_to_ok.observe(received_at.elapsed()));
        }
        if self.events_received_at.is_empty()
            && self.events_received_at.capacity() > MAX_IDLE_CAPACITY
        {
            self.events_received_at = VecDeque::new();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 結果を待つイベントが無くなったら_大きなバッファを手放す() {
        let mut awaited = AwaitedReceipts::default();
        for _ in 0..200 {
            awaited.expect(Instant::now());
        }
        for _ in 0..199 {
            awaited.arrive();
        }
        assert!(awaited.events_received_at.capacity() >= 200);
        awaited.arrive();
        assert_eq!(awaited.events_received_at.capacity(), 0);
        awaited.arrive();

        awaited.expect(Instant::now());
        awaited.arrive();
        assert!(awaited.events_received_at.capacity() <= MAX_IDLE_CAPACITY);
    }
}
