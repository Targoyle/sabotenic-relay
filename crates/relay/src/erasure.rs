use std::ops::ControlFlow;
use std::sync::mpsc::{RecvTimeoutError, Sender, SyncSender, sync_channel};
use std::time::Duration;

use sabotenic_proto::{Filter, Id, Pubkey};
use sabotenic_store::{Store, StoreError};

use crate::flow::WriterTask;
use crate::moderation::{Key, Rules};

const PATIENCE: Duration = Duration::from_secs(10);
const BEFORE_ANY_EXPIRATION: u64 = 0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Banned {
    Event(Key),
    Author(Key),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum NotErased {
    #[error("the writer did not finish in time")]
    TimedOut,
    #[error("the writer has stopped")]
    WriterStopped,
    #[error("the storage failed")]
    StorageFailed,
}

#[derive(Debug)]
pub struct EraseOrder {
    pub banned: Banned,
    has_erased: SyncSender<bool>,
}

#[derive(Debug, Clone)]
pub struct Eraser {
    writer: Sender<WriterTask>,
    patience: Duration,
}

impl Banned {
    pub fn erase_unless_unbanned(self, store: &Store, rules: &Rules) -> Result<bool, StoreError> {
        match self {
            Self::Event(id) => {
                let is_banned = rules.read(|state| state.events.bans(&id));
                Ok(is_banned && store.erase_event(id.bytes())?)
            }
            Self::Author(pubkey) => {
                let allowed_events = rules.read(|state| {
                    let allowed = state.events.allowed.keys().map(|id| *id.bytes());
                    let is_banned = state.pubkeys.bans(&pubkey);
                    is_banned.then(|| allowed.collect::<Vec<Id>>())
                });
                match allowed_events {
                    Some(kept) => store.erase_author(pubkey.bytes(), &kept),
                    None => Ok(false),
                }
            }
        }
    }
}

pub fn has_event_signed_by(store: &Store, id: &Id, author: &Pubkey) -> Result<bool, StoreError> {
    let filter = Filter {
        ids: Some(vec![*id]),
        authors: Some(vec![*author]),
        ..Filter::default()
    };
    let mut is_found = false;
    store.query_all(vec![filter], BEFORE_ANY_EXPIRATION, |_| {
        is_found = true;
        ControlFlow::Break(())
    })?;
    Ok(is_found)
}

impl EraseOrder {
    pub fn report(self, has_erased: bool) {
        let _ = self.has_erased.send(has_erased);
    }
}

impl Eraser {
    pub fn new(writer: Sender<WriterTask>) -> Self {
        Self::with_patience(writer, PATIENCE)
    }

    pub fn with_patience(writer: Sender<WriterTask>, patience: Duration) -> Self {
        Self { writer, patience }
    }

    pub fn erase(&self, banned: Banned) -> Result<(), NotErased> {
        let (has_erased, answer) = sync_channel(1);
        self.writer
            .send(WriterTask::Erase(EraseOrder { banned, has_erased }))
            .map_err(|_| NotErased::WriterStopped)?;
        match answer.recv_timeout(self.patience) {
            Ok(true) => Ok(()),
            Ok(false) => Err(NotErased::StorageFailed),
            Err(RecvTimeoutError::Timeout) => Err(NotErased::TimedOut),
            Err(RecvTimeoutError::Disconnected) => Err(NotErased::WriterStopped),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;
    use std::time::Instant;

    use super::*;

    const BANNED: [u8; 32] = [1; 32];

    #[test]
    fn 書き込みスレッドの報告を待って_結果を返す() {
        let (writer, tasks) = channel();
        let writing = std::thread::spawn(move || {
            for has_erased in [true, false] {
                let Ok(WriterTask::Erase(order)) = tasks.recv() else {
                    panic!("消去の依頼が届くはず");
                };
                assert_eq!(order.banned, Banned::Event(BANNED.into()));
                order.report(has_erased);
            }
        });
        let eraser = Eraser::new(writer);
        let banned = Banned::Event(BANNED.into());
        assert_eq!(eraser.erase(banned), Ok(()));
        assert_eq!(eraser.erase(banned), Err(NotErased::StorageFailed));
        writing.join().unwrap();
        assert_eq!(eraser.erase(banned), Err(NotErased::WriterStopped));
    }

    #[test]
    fn 報告が届かなければ_時間の上限で待つのをやめる() {
        let (writer, tasks) = channel();
        let eraser = Eraser::with_patience(writer, Duration::from_millis(20));
        let refused = eraser.erase(Banned::Author(BANNED.into()));
        assert_eq!(refused, Err(NotErased::TimedOut));
        let Ok(WriterTask::Erase(order)) = tasks.try_recv() else {
            panic!("消去の依頼が届くはず");
        };
        order.report(true);
    }

    #[test]
    fn 依頼が実行されずに捨てられたら_待たずに失敗する() {
        let (writer, tasks) = channel();
        let discarding = std::thread::spawn(move || drop(tasks.recv()));
        let started_at = Instant::now();
        let refused = Eraser::new(writer).erase(Banned::Event(BANNED.into()));
        assert_eq!(refused, Err(NotErased::WriterStopped));
        assert!(started_at.elapsed() < PATIENCE);
        discarding.join().unwrap();
    }
}
