//! The exclusive lock that makes agentd the only writer to a DB
//! (`core/log.md` invariant 5, `agentd/startup.md` step 1).

use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};

use super::{LogError, Result};

/// An exclusive advisory lock on a file, held until drop. The OS releases it
/// when the process dies, so a crash never leaves a stale lock.
#[derive(Debug)]
pub struct Lock {
    _file: File,
    path: PathBuf,
}

impl Lock {
    /// Takes the lock on `path` (`<data>/agentd.lock`), creating the file.
    /// Never waits.
    ///
    /// # Errors
    ///
    /// [`LogError::Locked`] when another holder has it; [`LogError::Storage`]
    /// when the file cannot be opened.
    pub fn acquire(path: &Path) -> Result<Self> {
        let file = OpenOptions::new().create(true).truncate(false).write(true).open(path)?;
        match file.try_lock() {
            Ok(()) => Ok(Self { _file: file, path: path.to_owned() }),
            Err(TryLockError::WouldBlock) => Err(LogError::Locked { path: path.to_owned() }),
            Err(TryLockError::Error(e)) => Err(e.into()),
        }
    }

    /// The locked file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exactly_one_holder_at_a_time() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agentd.lock");
        let first = Lock::acquire(&path).unwrap();
        assert_eq!(first.path(), path);
        let err = Lock::acquire(&path).unwrap_err();
        assert_eq!(err.code(), "conflict");
        assert!(err.to_string().contains("another agentd"), "{err}");
        drop(first);
        Lock::acquire(&path).unwrap();
    }

    #[test]
    fn a_missing_directory_is_a_storage_error() {
        let dir = tempfile::tempdir().unwrap();
        let err = Lock::acquire(&dir.path().join("no/such/agentd.lock")).unwrap_err();
        assert_eq!(err.code(), "error");
    }
}
