use std::fs::{File, TryLockError};
use std::path::Path;

use crate::{Result, StoreError};

const WRITER_LOCK: &str = "writer.lock";

pub(crate) fn lock_for_writing(folder: &Path) -> Result<File> {
    let lock = File::create(folder.join(WRITER_LOCK))?;
    match lock.try_lock() {
        Ok(()) => Ok(lock),
        Err(TryLockError::WouldBlock) => Err(StoreError::InUse),
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}
