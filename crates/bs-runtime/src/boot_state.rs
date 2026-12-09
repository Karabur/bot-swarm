//! What one run of Bot Swarm leaves for the next: the build it ran, when it started, and
//! whether it shut down cleanly (`<Bot Swarm home>/run/boot-state.json`).
//!
//! The next start reads it to write the restart notice ([`bs_core::RestartNotices`]): the
//! build change, and whether the previous run ended cleanly. The record is a small JSON file,
//! not a database row, so a rollback to an older build never meets a schema it does not know.
//! A missing or unreadable file means "the previous run is unknown"; it never stops a start.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

/// File name of the record in `<Bot Swarm home>/run`.
pub const BOOT_STATE_FILE: &str = "boot-state.json";

/// The record of one run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootState {
    /// Build that ran, if the app knew it.
    pub build_id: Option<String>,
    /// When the run started.
    pub booted_at_ms: i64,
    /// Process of the run (a clean shutdown marks only its own record).
    pub pid: u32,
    /// When the run shut down cleanly. `None` while it runs, and after a crash.
    #[serde(default)]
    pub clean_shutdown_at_ms: Option<i64>,
}

/// `<Bot Swarm home>/run/boot-state.json`.
pub fn boot_state_path(bot_swarm_home: &Path) -> PathBuf {
    bot_swarm_home.join("run").join(BOOT_STATE_FILE)
}

/// The record at `path`. `None` when it is missing or unreadable.
pub fn read(path: &Path) -> Option<BootState> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
        Err(err) => {
            tracing::warn!(path = %path.display(), error = %err, "cannot read the boot state");
            return None;
        }
    };
    match serde_json::from_slice(&bytes) {
        Ok(state) => Some(state),
        Err(err) => {
            tracing::warn!(path = %path.display(), error = %err, "the boot state is not valid; the previous run is unknown");
            None
        }
    }
}

/// Writes `state` to `path` (atomically).
pub fn write(path: &Path, state: &BootState) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_vec_pretty(state).map_err(std::io::Error::other)?;
    crate::self_update::store::write_atomic(path, &json)
}

/// The record that this process wrote at its start, for [`mark_clean_shutdown`].
static THIS_RUN: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Records the start of this run at `path` and returns the record of the previous run.
pub fn begin_run(path: &Path, build_id: Option<String>, booted_at_ms: i64) -> Option<BootState> {
    let previous = read(path);
    let state = BootState {
        build_id,
        booted_at_ms,
        pid: std::process::id(),
        clean_shutdown_at_ms: None,
    };
    if let Err(err) = write(path, &state) {
        tracing::warn!(path = %path.display(), error = %err, "cannot write the boot state");
    }
    *THIS_RUN.lock().unwrap_or_else(|p| p.into_inner()) = Some(path.to_path_buf());
    previous
}

/// Marks the run of this process as cleanly shut down. Call when the shutdown drain is done.
pub fn mark_clean_shutdown() {
    let Some(path) = THIS_RUN.lock().unwrap_or_else(|p| p.into_inner()).clone() else {
        return;
    };
    mark_clean_shutdown_at(&path);
}

/// Marks the record at `path` as cleanly shut down, if this process wrote it.
fn mark_clean_shutdown_at(path: &Path) {
    let Some(mut state) = read(path) else {
        return;
    };
    // Another process (a newer run) owns the record now.
    if state.pid != std::process::id() {
        return;
    }
    state.clean_shutdown_at_ms = Some(chrono::Utc::now().timestamp_millis());
    if let Err(err) = write(path, &state) {
        tracing::warn!(path = %path.display(), error = %err, "cannot mark the clean shutdown");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_or_corrupt_record_is_unknown_and_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = boot_state_path(dir.path());
        assert_eq!(begin_run(&path, Some("b1".to_owned()), 10), None);

        std::fs::write(&path, b"{not json").unwrap();
        assert_eq!(begin_run(&path, Some("b2".to_owned()), 20), None);

        let previous = begin_run(&path, Some("b3".to_owned()), 30).expect("previous run");
        assert_eq!(previous.build_id.as_deref(), Some("b2"));
        assert_eq!(previous.booted_at_ms, 20);
        assert_eq!(previous.clean_shutdown_at_ms, None);
    }

    #[test]
    fn a_clean_shutdown_marks_only_the_record_of_this_process() {
        let dir = tempfile::tempdir().unwrap();
        let path = boot_state_path(dir.path());
        begin_run(&path, Some("b1".to_owned()), 10);
        mark_clean_shutdown_at(&path);
        assert!(read(&path).unwrap().clean_shutdown_at_ms.is_some());

        let mut other = read(&path).unwrap();
        other.pid = other.pid.wrapping_add(1);
        other.clean_shutdown_at_ms = None;
        write(&path, &other).unwrap();
        mark_clean_shutdown_at(&path);
        assert_eq!(read(&path).unwrap().clean_shutdown_at_ms, None);
    }
}
