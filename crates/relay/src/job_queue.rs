use std::collections::VecDeque;
use std::fmt::{self, Debug, Formatter};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, Thread};

use tokio::sync::{Semaphore, TryAcquireError};

pub fn job_queue<T>(capacity: usize) -> (JobSender<T>, JobReceiver<T>) {
    let queue = Arc::new(Queue {
        state: Mutex::new(State {
            jobs: VecDeque::new(),
            idle_threads: Vec::new(),
            is_closed: false,
        }),
        room: Semaphore::new(capacity),
    });
    let sender = JobSender(Arc::new(ClosingWhenDropped(Arc::clone(&queue))));
    (sender, JobReceiver(queue))
}

struct Queue<T> {
    state: Mutex<State<T>>,
    room: Semaphore,
}

struct State<T> {
    jobs: VecDeque<T>,
    idle_threads: Vec<Thread>,
    is_closed: bool,
}

impl<T> Queue<T> {
    fn state(&self) -> MutexGuard<'_, State<T>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn push(&self, job: T) {
        let mut state = self.state();
        state.jobs.push_back(job);
        let last_to_become_idle = state.idle_threads.pop();
        drop(state);
        if let Some(thread) = last_to_become_idle {
            thread.unpark();
        }
    }
}

struct ClosingWhenDropped<T>(Arc<Queue<T>>);

impl<T> Drop for ClosingWhenDropped<T> {
    fn drop(&mut self) {
        let mut state = self.0.state();
        state.is_closed = true;
        let idle_threads = std::mem::take(&mut state.idle_threads);
        drop(state);
        for thread in idle_threads {
            thread.unpark();
        }
    }
}

pub struct JobSender<T>(Arc<ClosingWhenDropped<T>>);

impl<T> Clone for JobSender<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T> JobSender<T> {
    pub fn try_send(&self, job: T) -> Result<(), T> {
        let queue = &self.0.0;
        match queue.room.try_acquire() {
            Ok(place) => {
                place.forget();
                queue.push(job);
                Ok(())
            }
            Err(TryAcquireError::NoPermits | TryAcquireError::Closed) => Err(job),
        }
    }

    pub async fn send(&self, job: T) {
        let queue = &self.0.0;
        if let Ok(place) = queue.room.acquire().await {
            place.forget();
            queue.push(job);
        }
    }
}

impl<T> Debug for JobSender<T> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let queue = Arc::clone(&self.0.0);
        f.debug_tuple("JobSender")
            .field(&WaitingJobs(queue))
            .finish()
    }
}

pub struct JobReceiver<T>(Arc<Queue<T>>);

impl<T> Clone for JobReceiver<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T> JobReceiver<T> {
    pub fn recv(&self) -> Option<T> {
        let mut state = self.0.state();
        loop {
            if let Some(job) = state.jobs.pop_front() {
                drop(state);
                self.0.room.add_permits(1);
                return Some(job);
            }
            if state.is_closed {
                return None;
            }
            let this_thread = thread::current();
            let id = this_thread.id();
            state.idle_threads.push(this_thread);
            drop(state);
            thread::park();
            state = self.0.state();
            state.idle_threads.retain(|idle| idle.id() != id);
        }
    }

    pub fn waiting_jobs(&self) -> WaitingJobs<T> {
        WaitingJobs(Arc::clone(&self.0))
    }

    #[cfg(test)]
    pub fn try_recv(&self) -> Option<T> {
        let job = self.0.state().jobs.pop_front()?;
        self.0.room.add_permits(1);
        Some(job)
    }
}

impl<T> Debug for JobReceiver<T> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_tuple("JobReceiver")
            .field(&self.waiting_jobs())
            .finish()
    }
}

pub struct WaitingJobs<T>(Arc<Queue<T>>);

impl<T> WaitingJobs<T> {
    pub fn count(&self) -> usize {
        self.0.state().jobs.len()
    }
}

impl<T> Clone for WaitingJobs<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T> Debug for WaitingJobs<T> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_tuple("WaitingJobs").field(&self.count()).finish()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use super::*;

    const PATIENCE: Duration = Duration::from_secs(20);

    fn wait_until_idle<T>(queue: &JobReceiver<T>, threads: usize) {
        let deadline = Instant::now() + PATIENCE;
        while queue.0.state().idle_threads.len() != threads {
            assert!(Instant::now() < deadline, "スレッドが待機に戻らない");
            thread::yield_now();
        }
    }

    #[test]
    fn 上限まで入ると送信を断り_1_件取り出すと_1_件分だけ空く() {
        let (sender, receiver) = job_queue(2);
        assert_eq!(
            [1, 2, 3].map(|job| sender.try_send(job)),
            [Ok(()), Ok(()), Err(3)]
        );
        assert_eq!(receiver.recv(), Some(1));
        assert_eq!([4, 5].map(|job| sender.try_send(job)), [Ok(()), Err(5)]);
        assert_eq!([receiver.recv(), receiver.recv()], [Some(2), Some(4)]);
    }

    #[test]
    fn 満杯のときの送信は空くまで待ち_待った順に入る() {
        let (sender, receiver) = job_queue(1);
        sender.try_send(0).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let sending = thread::spawn(move || {
            runtime.block_on(async {
                tokio::join!(sender.send(1), sender.send(2), sender.send(3));
            });
        });
        let received: Vec<_> = std::iter::from_fn(|| receiver.recv()).collect();
        sending.join().unwrap();
        assert_eq!(received, [0, 1, 2, 3]);
    }

    #[test]
    fn 最後の送信側が無くなると_残りを渡してから待機中の全スレッドを終える() {
        let (sender, receiver) = job_queue(8);
        let threads: Vec<_> = (0..3)
            .map(|_| {
                let receiver = receiver.clone();
                thread::spawn(move || std::iter::from_fn(|| receiver.recv()).count())
            })
            .collect();
        wait_until_idle(&receiver, 3);
        let other_sender = sender.clone();
        drop(sender);
        assert_eq!(receiver.0.state().idle_threads.len(), 3);
        for job in 0..5 {
            other_sender.try_send(job).unwrap();
        }
        drop(other_sender);
        let received: usize = threads.into_iter().map(|t| t.join().unwrap()).sum();
        assert_eq!(received, 5);
        assert_eq!(receiver.recv(), None);
    }

    #[test]
    fn 待機中の件数を読む側が残っていても_送信側が無くなれば閉じる() {
        let (sender, receiver) = job_queue(4);
        let waiting = receiver.waiting_jobs();
        assert_eq!(waiting.count(), 0);
        sender.try_send(1).unwrap();
        sender.try_send(2).unwrap();
        assert_eq!(waiting.count(), 2);
        assert_eq!(format!("{sender:?}"), "JobSender(WaitingJobs(2))");
        drop(sender);
        assert_eq!([receiver.recv(), receiver.recv()], [Some(1), Some(2)]);
        assert_eq!((receiver.recv(), waiting.count()), (None, 0));
    }

    #[test]
    fn 間を空けて届く仕事は_最後に待機したスレッドが続けて処理する() {
        let (sender, receiver) = job_queue(1);
        let (report, handled_by) = mpsc::channel();
        for _ in 0..3 {
            let (receiver, report) = (receiver.clone(), report.clone());
            thread::spawn(move || {
                while receiver.recv().is_some() {
                    report.send(thread::current().id()).unwrap();
                }
            });
        }
        let mut handlers = Vec::new();
        for job in 0..20 {
            wait_until_idle(&receiver, 3);
            sender.try_send(job).unwrap();
            handlers.push(handled_by.recv_timeout(PATIENCE).unwrap());
        }
        assert!(handlers.iter().all(|handler| *handler == handlers[0]));
    }

    #[test]
    fn 多数のスレッドで受け渡しても_すべての仕事を_1_回ずつ渡す() {
        const JOBS_PER_SENDER: usize = 5_000;
        const SENDERS: usize = 3;
        let (sender, receiver) = job_queue(4);
        let sending: Vec<_> = (0..SENDERS)
            .map(|of_sender| {
                let sender = sender.clone();
                thread::spawn(move || {
                    for at in 0..JOBS_PER_SENDER {
                        let mut job = of_sender * JOBS_PER_SENDER + at;
                        while let Err(refused) = sender.try_send(job) {
                            job = refused;
                            thread::yield_now();
                        }
                    }
                })
            })
            .collect();
        drop(sender);
        let receiving: Vec<_> = (0..4)
            .map(|_| {
                let receiver = receiver.clone();
                thread::spawn(move || std::iter::from_fn(|| receiver.recv()).collect::<Vec<_>>())
            })
            .collect();
        sending.into_iter().for_each(|t| t.join().unwrap());
        let mut received: Vec<usize> = receiving
            .into_iter()
            .flat_map(|t| t.join().unwrap())
            .collect();
        received.sort_unstable();
        assert!(received.into_iter().eq(0..SENDERS * JOBS_PER_SENDER));
    }
}
