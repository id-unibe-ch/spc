//! Single-instance lock of `spc daemon`: an exclusive advisory lock on
//! `$XDG_STATE_HOME/spc/daemon.lock` (or the local data directory), held for the daemon's
//! lifetime. The operating system releases it when the process ends, even after a crash.
//! The holder writes its PID into `daemon.pid` beside it for messages: Windows locks are
//! mandatory, so other processes cannot read the locked file itself.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};

use anyhow::Context;

const FILE_NAME: &str = "daemon.lock";

pub fn path() -> anyhow::Result<PathBuf> {
    let dir = dirs::state_dir()
        .or_else(dirs::data_local_dir)
        .context("could not determine the state directory")?;
    Ok(dir.join("spc").join(FILE_NAME))
}

/// Held while alive; dropping it releases the lock.
#[derive(Debug)]
pub struct Lock {
    file: File,
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = File::unlock(&self.file);
    }
}

/// Takes the lock; `None` while another process holds it.
pub fn acquire(path: &Path) -> anyhow::Result<Option<Lock>> {
    let Some(file) = try_lock(path)? else {
        return Ok(None);
    };
    let pid_path = pid_path(path);
    std::fs::write(&pid_path, std::process::id().to_string())
        .with_context(|| format!("could not write {}", pid_path.display()))?;
    Ok(Some(Lock { file }))
}

/// Whether another process holds the lock.
pub fn is_held(path: &Path) -> anyhow::Result<bool> {
    Ok(try_lock(path)?.is_none())
}

/// The PID written by the holder, if readable.
pub fn holder_pid(path: &Path) -> Option<u32> {
    std::fs::read_to_string(pid_path(path))
        .ok()?
        .trim()
        .parse()
        .ok()
}

fn pid_path(lock: &Path) -> PathBuf {
    lock.with_extension("pid")
}

fn try_lock(path: &Path) -> anyhow::Result<Option<File>> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("could not create {}", dir.display()))?;
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .with_context(|| format!("could not open {}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => {
            Err(error).with_context(|| format!("could not lock {}", path.display()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_is_exclusive_until_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("spc").join(FILE_NAME);
        assert!(!is_held(&path).unwrap());

        let lock = acquire(&path).unwrap().expect("first lock");
        assert!(is_held(&path).unwrap());
        assert!(acquire(&path).unwrap().is_none());
        assert_eq!(holder_pid(&path), Some(std::process::id()));

        drop(lock);
        assert!(!is_held(&path).unwrap());
        let reacquired = acquire(&path).unwrap().expect("lock after drop");
        drop(reacquired);
        assert!(!is_held(&path).unwrap());
    }
}
