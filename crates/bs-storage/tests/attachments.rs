//! Clean-up of chat attachment files (`<home>/attachments/<session_id>/`).

use anyhow::Result;
use bs_proto::{SessionId, SessionKind, SessionState};
use bs_storage::{AppPaths, AttachmentSweepReport, NewSessionEvent, SessionRecord, StorageDb};
use std::time::Duration;
use tempfile::TempDir;

fn chat_session(session_id: &SessionId) -> SessionRecord {
    SessionRecord {
        session_id: session_id.clone(),
        project_id: None,
        bot_id: None,
        kind: SessionKind::Chat,
        channel_key: None,
        origin_session_id: None,
        title: "chat".to_owned(),
        state: SessionState::Completed,
        worktree_path: None,
        worktree_branch: None,
        trigger_provenance: None,
        created_at_ms: 1,
        updated_at_ms: 1,
    }
}

/// Files stay while a stored message (or a queued turn) names them; the maintenance sweep
/// deletes the others after the grace period: retention removed their event, or the session
/// is gone.
#[tokio::test]
async fn sweep_keeps_referenced_files_only() -> Result<()> {
    let dir = TempDir::new()?;
    let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
    let paths = AppPaths::new(dir.path());
    let live = SessionId::new_ulid();
    let gone = SessionId::new_ulid();
    db.sessions().upsert_session(&chat_session(&live)).await?;
    let kept = bs_proto::new_attachment_id();
    let queued = bs_proto::new_attachment_id();
    let orphan = bs_proto::new_attachment_id();
    db.sessions()
        .append_session_event(&NewSessionEvent {
            session_id: live.clone(),
            seq: None,
            role: "user".to_owned(),
            payload: serde_json::json!({
                "text": "look",
                "attachments": [{ "id": kept, "label": "image 1", "mime": "image/png", "size": 4 }],
            }),
            created_at_ms: 2,
        })
        .await?;
    let origin = serde_json::json!({
        "origin": "user",
        "attachments": [{ "id": queued, "label": "image 1", "mime": "image/png", "size": 4 }],
    });
    db.sessions()
        .insert_pending_chat_turn(&live, "", "user", Some(&origin), 3)
        .await?;
    let live_dir = paths.session_attachments_dir(&live)?;
    let gone_dir = paths.session_attachments_dir(&gone)?;
    std::fs::create_dir_all(&live_dir)?;
    std::fs::create_dir_all(&gone_dir)?;
    for id in [&kept, &queued, &orphan] {
        std::fs::write(live_dir.join(format!("{id}.png")), b"\x89PNG")?;
    }
    std::fs::write(gone_dir.join(format!("{orphan}.png")), b"\x89PNG")?;
    // A folder whose name is not a session id is never touched.
    let stranger = paths.attachments_dir().join("not-a-session");
    std::fs::create_dir_all(&stranger)?;

    // Within the grace period nothing goes: the host writes a file before the event.
    let report = db
        .sweep_chat_attachments(&paths.attachments_dir(), Duration::from_secs(3600))
        .await?;
    assert_eq!(report, AttachmentSweepReport::default());
    assert!(live_dir.join(format!("{orphan}.png")).exists());

    let report = db
        .sweep_chat_attachments(&paths.attachments_dir(), Duration::ZERO)
        .await?;
    assert_eq!(report.files_deleted, 2);
    assert_eq!(report.dirs_deleted, 1);
    assert!(live_dir.join(format!("{kept}.png")).exists());
    assert!(live_dir.join(format!("{queued}.png")).exists());
    assert!(!live_dir.join(format!("{orphan}.png")).exists());
    assert!(!gone_dir.exists());
    assert!(stranger.exists());

    // The session is deleted (its events and queued turns go with it): so do its files.
    assert!(db.sessions().delete_session(&live).await?);
    let report = db
        .sweep_chat_attachments(&paths.attachments_dir(), Duration::ZERO)
        .await?;
    assert_eq!(report.files_deleted, 2);
    assert!(!live_dir.exists());
    Ok(())
}

#[tokio::test]
async fn sweep_without_an_attachments_folder_does_nothing() -> Result<()> {
    let dir = TempDir::new()?;
    let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
    let report = db
        .sweep_chat_attachments(&dir.path().join("attachments"), Duration::ZERO)
        .await?;
    assert_eq!(report, AttachmentSweepReport::default());
    Ok(())
}

#[test]
fn session_attachment_dirs_need_a_plain_session_id() {
    let paths = AppPaths::new("/home");
    assert!(paths
        .session_attachments_dir(&SessionId::new("sess_01jzabc"))
        .is_ok());
    for bad in [
        "../sess_x",
        "sess_",
        "sess_a/b",
        "sess_..",
        "bot_main",
        "sess_a b",
    ] {
        assert!(
            paths.session_attachments_dir(&SessionId::new(bad)).is_err(),
            "{bad}"
        );
    }
}
