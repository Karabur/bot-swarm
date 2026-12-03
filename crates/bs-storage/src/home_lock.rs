//! Single-owner lock on a Bot Swarm home directory (review-3 R8, F11).
//!
//! The desktop app and `bot-swarm-daemon run` each own a home for as long as they
//! run: they bind its sockets, recover its sessions and fire its timers. Two owners
//! of one home would steal each other's MCP socket, recover each other's live
//! sessions and fire cron twice. Each owner therefore takes an exclusive advisory
//! lock (`flock`) on `<home>/bot-swarm.lock` before it opens `state.db`, and keeps it
//! until it exits. The kernel drops the lock when the process dies, so a crash never
//! leaves a stale lock behind.
//!
//! Short CLI commands (`sandbox`, `access`, `security`, offline `status`) do not take
//! this lock: they are not owners, and SQLite's own locking keeps their writes safe
//! next to a running owner. Commands that replace the database file (`restore`)
//! must take it.

use crate::error::{Result, StorageError};
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// File name of the lock inside the home directory.
pub const HOME_LOCK_FILE: &str = "bot-swarm.lock";

/// Held exclusive lock on a Bot Swarm home. The lock is released on drop.
#[derive(Debug)]
pub struct HomeLock {
    path: PathBuf,
    _file: File,
}

impl HomeLock {
    /// Takes the exclusive lock on `home_dir`, creating the directory if needed.
    ///
    /// Fails at once with [`StorageError::HomeLocked`] when another process holds it.
    pub fn acquire(home_dir: &Path) -> Result<Self> {
        crate::fs_perms::create_private_dir_all(home_dir)?;
        let path = home_dir.join(HOME_LOCK_FILE);
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&path)?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                let mut holder = String::new();
                let _ = file.read_to_string(&mut holder);
                let holder = holder.trim();
                return Err(StorageError::HomeLocked {
                    home: home_dir.to_path_buf(),
                    holder: if holder.is_empty() {
                        "unknown pid".to_owned()
                    } else {
                        format!("pid {holder}")
                    },
                });
            }
            Err(TryLockError::Error(err)) => return Err(err.into()),
        }
        // Record the owner for the error message of the next process; best effort.
        let _ = file.set_len(0);
        let _ = file.seek(SeekFrom::Start(0));
        let _ = writeln!(file, "{}", std::process::id());
        let _ = file.flush();
        Ok(Self { path, _file: file })
    }

    /// Path of the lock file.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_lock_on_same_home_fails_until_first_is_dropped() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path().join("home");
        let first = HomeLock::acquire(&home).expect("first lock");
        let err = HomeLock::acquire(&home).expect_err("second lock must fail");
        match &err {
            StorageError::HomeLocked { holder, .. } => {
                assert!(holder.contains(&std::process::id().to_string()), "{holder}");
            }
            other => panic!("unexpected error: {other:?}"),
        }
        assert!(err.to_string().contains("already owns"), "{err}");
        drop(first);
        let _again = HomeLock::acquire(&home).expect("lock after release");
    }

    #[test]
    fn different_homes_do_not_conflict() {
        let dir = tempfile::tempdir().expect("tempdir");
        let _a = HomeLock::acquire(&dir.path().join("a")).expect("a");
        let _b = HomeLock::acquire(&dir.path().join("b")).expect("b");
    }
}
