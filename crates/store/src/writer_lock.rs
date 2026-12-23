use std::fs::{File, TryLockError};
use std::path::Path;

use crate::{Result, StoreError};

const WRITER_LOCK: &str = "writer.lock";

#[derive(Debug)]
pub(crate) struct WriterLock(File);

impl Drop for WriterLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

pub(crate) fn lock_for_writing(folder: &Path) -> Result<WriterLock> {
    let lock = File::create(folder.join(WRITER_LOCK))?;
    match lock.try_lock() {
        Ok(()) => Ok(WriterLock(lock)),
        Err(TryLockError::WouldBlock) => Err(StoreError::InUse),
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 記述子の複製が残っていても_破棄した時点で解放する() {
        let test_binary = std::env::current_exe().unwrap();
        let dir = tempfile::tempdir_in(test_binary.parent().unwrap()).unwrap();
        let lock = lock_for_writing(dir.path()).unwrap();
        let copy_in_child_process = lock.0.try_clone().unwrap();
        assert!(matches!(
            lock_for_writing(dir.path()),
            Err(StoreError::InUse)
        ));
        drop(lock);
        lock_for_writing(dir.path()).unwrap();
        drop(copy_in_child_process);
    }
}
