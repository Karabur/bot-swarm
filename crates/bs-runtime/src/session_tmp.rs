//! Removes the per-session `TMPDIR`s of finished sessions (review-3 R11).
//!
//! Each turn runs with `TMPDIR=<session_tmp_root>/<session_id>` (see the executor). The
//! directory is reused by every turn of the session, so it can only go once the session
//! has ended. A sweep removes the directory of every session that this database knows
//! to be finished (`completed`, `failed`, `cancelled`) once nothing changed in it for
//! [`MIN_IDLE`]. Directories of sessions this database does not know are left alone:
//! the root is shared per OS user, so they may belong to another Bot Swarm home.

use bs_proto::SessionId;
use bs_storage::StorageDb;
use std::path::Path;
use std::time::{Duration, SystemTime};

/// A finished session's directory is kept this long after its last change, so a turn
/// that is still winding down is not disturbed.
pub const MIN_IDLE: Duration = Duration::from_secs(10 * 60);

/// How often the runtime sweeps.
pub const SWEEP_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// Removes the temp dirs of finished sessions under `root`. Returns how many it removed.
pub async fn sweep_finished_session_tmp_dirs(
    db: &StorageDb,
    root: &Path,
    min_idle: Duration,
) -> usize {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(_) => return 0,
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let idle = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|modified| SystemTime::now().duration_since(modified).ok())
            .unwrap_or(Duration::ZERO);
        if idle < min_idle {
            continue;
        }
        let session_id = SessionId::new(name);
        let finished = match db.sessions().get_session(&session_id).await {
            Ok(Some(record)) => record.state.is_terminal(),
            _ => false,
        };
        if !finished {
            continue;
        }
        match std::fs::remove_dir_all(&path) {
            Ok(()) => removed += 1,
            Err(err) => {
                tracing::debug!(error = %err, dir = %path.display(), "cannot remove session temp dir");
            }
        }
    }
    removed
}

/// Sweeps now and then every [`SWEEP_INTERVAL`], for as long as the future is polled.
pub async fn run_session_tmp_sweeper(db: StorageDb, root: std::path::PathBuf) {
    let mut ticker = tokio::time::interval(SWEEP_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticker.tick().await;
        let removed = sweep_finished_session_tmp_dirs(&db, &root, MIN_IDLE).await;
        if removed > 0 {
            tracing::info!(removed, "removed temp dirs of finished sessions");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bs_proto::{SessionKind, SessionState};
    use bs_storage::SessionRecord;

    async fn session(db: &StorageDb, id: &str, state: SessionState) -> anyhow::Result<SessionId> {
        let session_id = SessionId::new(id);
        db.sessions()
            .upsert_session(&SessionRecord {
                session_id: session_id.clone(),
                project_id: None,
                bot_id: None,
                kind: SessionKind::Task,
                channel_key: None,
                origin_session_id: None,
                title: id.to_owned(),
                state,
                worktree_path: None,
                worktree_branch: None,
                trigger_provenance: None,
                created_at_ms: 1,
                updated_at_ms: 1,
            })
            .await?;
        Ok(session_id)
    }

    #[tokio::test]
    async fn only_finished_known_sessions_lose_their_temp_dir() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let db = StorageDb::open_and_migrate(tmp.path().join("state.db")).await?;
        let root = tmp.path().join("sessions");
        let done = session(&db, "ses_done", SessionState::Completed).await?;
        let live = session(&db, "ses_live", SessionState::WaitingInput).await?;
        for name in [done.as_str(), live.as_str(), "ses_other_home"] {
            std::fs::create_dir_all(root.join(name))?;
            std::fs::write(root.join(name).join("scratch"), b"x")?;
        }

        // A dir that changed recently stays.
        assert_eq!(
            sweep_finished_session_tmp_dirs(&db, &root, Duration::from_secs(3600)).await,
            0
        );
        assert_eq!(
            sweep_finished_session_tmp_dirs(&db, &root, Duration::ZERO).await,
            1
        );
        assert!(!root.join(done.as_str()).exists());
        assert!(root.join(live.as_str()).exists());
        assert!(root.join("ses_other_home").exists());
        Ok(())
    }
}
