//! Owner-only permissions for the Bot Swarm home and `state.db` (review-3 F10).
//!
//! `state.db` holds every message, approval and audit row. On a multi-user host the
//! default umask would leave the home `0755` and the database `0644`, readable by every
//! local user. The home and its directories are kept `0700` and the database files
//! (`state.db`, `-wal`, `-shm`, backups) `0600`. Existing installs are fixed at boot.

use crate::error::Result;
use std::path::{Path, PathBuf};

/// Mode of directories under the home.
pub const PRIVATE_DIR_MODE: u32 = 0o700;
/// Mode of the database and its side files.
pub const PRIVATE_FILE_MODE: u32 = 0o600;

/// Creates `dir` (and missing parents) with mode `0700`, then sets `dir` itself to
/// `0700` so an existing directory is tightened too. Parents that already exist keep
/// their mode.
pub fn create_private_dir_all(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(PRIVATE_DIR_MODE)
            .create(dir)?;
        let current = std::fs::metadata(dir)?.permissions().mode() & 0o777;
        if current != PRIVATE_DIR_MODE {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(PRIVATE_DIR_MODE))?;
        }
    }
    #[cfg(not(unix))]
    std::fs::create_dir_all(dir)?;
    Ok(())
}

/// Sets `path` to `0600` if it exists.
pub fn restrict_file(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        match std::fs::metadata(path) {
            Ok(meta) => {
                if meta.permissions().mode() & 0o777 != PRIVATE_FILE_MODE {
                    std::fs::set_permissions(
                        path,
                        std::fs::Permissions::from_mode(PRIVATE_FILE_MODE),
                    )?;
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// The database file and its WAL and shared-memory side files.
pub fn sqlite_files(db_path: &Path) -> [PathBuf; 3] {
    let with_suffix = |suffix: &str| {
        let mut name = db_path.as_os_str().to_owned();
        name.push(suffix);
        PathBuf::from(name)
    };
    [
        db_path.to_path_buf(),
        with_suffix("-wal"),
        with_suffix("-shm"),
    ]
}

/// Creates `db_path` empty with mode `0600` if it does not exist yet. SQLite gives the
/// WAL and shared-memory files the mode of the main file, so they start private too.
pub fn precreate_private_file(db_path: &Path) -> Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(PRIVATE_FILE_MODE);
    }
    options.open(db_path)?;
    Ok(())
}

/// Sets the database and its side files to `0600` (fixes installs made before F10).
pub fn restrict_sqlite_files(db_path: &Path) -> Result<()> {
    for path in sqlite_files(db_path) {
        restrict_file(&path)?;
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777
    }

    #[test]
    fn existing_open_dir_is_tightened() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path().join("home");
        std::fs::create_dir(&home).expect("mkdir");
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        create_private_dir_all(&home).expect("private");
        assert_eq!(mode(&home), 0o700);
        let nested = home.join("a/b");
        create_private_dir_all(&nested).expect("nested");
        assert_eq!(mode(&home.join("a")), 0o700);
        assert_eq!(mode(&nested), 0o700);
    }

    #[test]
    fn sqlite_files_are_restricted() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = dir.path().join("state.db");
        for path in sqlite_files(&db) {
            std::fs::write(&path, b"").expect("write");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        }
        restrict_sqlite_files(&db).expect("restrict");
        for path in sqlite_files(&db) {
            assert_eq!(mode(&path), 0o600, "{}", path.display());
        }
    }
}
