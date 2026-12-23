use std::io::{self, BufRead};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread::JoinHandle;

use sabotenic_store::StoreError;

use super::ImportError;
use super::check::{Checked, Checker};
use crate::commands::lines::{Line, Lines};

const CHUNKS_WAITING_PER_THREAD: usize = 2;

type CheckedChunk = Vec<Result<Checked, StoreError>>;

struct Worker {
    checked: Receiver<CheckedChunk>,
    thread: JoinHandle<()>,
}

pub struct Pipeline {
    workers: Vec<Worker>,
    reader: JoinHandle<io::Result<()>>,
    chunks_received: usize,
}

impl Pipeline {
    pub fn start(
        lines: Lines<impl BufRead + Send + 'static>,
        checker: &Arc<Checker>,
        threads: usize,
    ) -> Result<Self, ImportError> {
        let mut to_workers = Vec::new();
        let mut workers = Vec::new();
        for _ in 0..threads.max(1) {
            let (to_worker, unchecked) = sync_channel(CHUNKS_WAITING_PER_THREAD);
            let (to_saver, checked) = sync_channel(CHUNKS_WAITING_PER_THREAD);
            let checker = Arc::clone(checker);
            let thread = spawn("check", move || check_all(&checker, &unchecked, &to_saver))?;
            to_workers.push(to_worker);
            workers.push(Worker { checked, thread });
        }
        Ok(Self {
            workers,
            reader: spawn("read", move || read_all(lines, &to_workers))?,
            chunks_received: 0,
        })
    }

    pub fn next_chunk(&mut self) -> Option<CheckedChunk> {
        let turn = self.chunks_received % self.workers.len();
        let chunk = self.workers.get(turn)?.checked.recv().ok()?;
        self.chunks_received += 1;
        Some(chunk)
    }

    pub fn finish(self) -> Result<(), ImportError> {
        for worker in self.workers {
            drop(worker.checked);
            worker
                .thread
                .join()
                .map_err(|_| ImportError::ThreadStopped)?;
        }
        let read = self.reader.join().map_err(|_| ImportError::ThreadStopped)?;
        read.map_err(ImportError::Read)
    }
}

fn spawn<T: Send + 'static>(
    name: &str,
    run: impl FnOnce() -> T + Send + 'static,
) -> Result<JoinHandle<T>, ImportError> {
    let thread = std::thread::Builder::new().name(name.to_owned());
    thread.spawn(run).map_err(ImportError::Spawn)
}

fn read_all(
    mut lines: Lines<impl BufRead>,
    to_workers: &[SyncSender<Vec<Line>>],
) -> io::Result<()> {
    for to_worker in to_workers.iter().cycle() {
        let chunk = lines.next_chunk()?;
        if chunk.is_empty() || to_worker.send(chunk).is_err() {
            break;
        }
    }
    Ok(())
}

fn check_all(
    checker: &Checker,
    unchecked: &Receiver<Vec<Line>>,
    to_saver: &SyncSender<CheckedChunk>,
) {
    for chunk in unchecked {
        let checked = chunk.into_iter().map(|line| checker.check(line)).collect();
        if to_saver.send(checked).is_err() {
            break;
        }
    }
}
