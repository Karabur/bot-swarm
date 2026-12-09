//! Files attached to a chat turn: where the turn finds them.
//!
//! The host stores each file in `<home>/attachments/<session_id>/<id>.<ext>`. An API harness
//! reads it there (in the host). A CLI harness runs in the kernel sandbox, where the home is
//! denied, so each turn copies its files into the session's temp folder
//! (`<session_tmp>/attachments/`), which the sandbox already lets the CLI read and write. No
//! sandbox rule changes.

use bs_harnesses::TurnAttachment;
use bs_proto::{ChatAttachment, SessionId, MAX_CHAT_ATTACHMENT_BYTES};
use bs_storage::AppPaths;
use std::path::Path;
use tokio::io::AsyncWriteExt as _;

/// Name of the folder in the session temp folder that holds the turn's copies.
pub const SESSION_TMP_ATTACHMENTS_DIR: &str = "attachments";

/// The stored files of `attachments`, from their checked ids.
pub(crate) fn stored_turn_attachments(
    bot_swarm_home: &Path,
    session_id: &SessionId,
    attachments: &[ChatAttachment],
) -> Result<Vec<TurnAttachment>, String> {
    if attachments.is_empty() {
        return Ok(Vec::new());
    }
    let dir = AppPaths::new(bot_swarm_home)
        .session_attachments_dir(session_id)
        .map_err(|e| e.to_string())?;
    attachments
        .iter()
        .map(|att| {
            let file = att
                .file_name()
                .ok_or_else(|| format!("attachment `{}` has an invalid id or type", att.id))?;
            Ok(TurnAttachment {
                label: att.label.clone(),
                mime: att.mime.clone(),
                size: att.size,
                path: dir.join(file),
            })
        })
        .collect()
}

/// Copies the turn's files into `<session_tmp>/attachments/` and points `attachments` at the
/// copies.
///
/// The sandboxed CLI can write the session temp folder, so nothing found there is trusted: a
/// link or a file in place of the folder is removed, and each copy is created new
/// (`O_EXCL`), so a planted link is never followed by this host-side write.
pub(crate) async fn copy_into_session_tmp(
    attachments: &mut [TurnAttachment],
    session_tmp: &Path,
) -> Result<(), String> {
    if attachments.is_empty() {
        return Ok(());
    }
    let dir = session_tmp.join(SESSION_TMP_ATTACHMENTS_DIR);
    match tokio::fs::symlink_metadata(&dir).await {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => tokio::fs::remove_file(&dir)
            .await
            .map_err(|e| format!("cannot replace `{}`: {e}", dir.display()))?,
        Err(_) => {}
    }
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| format!("cannot create `{}`: {e}", dir.display()))?;
    for att in attachments.iter_mut() {
        let source = &att.path;
        let meta = tokio::fs::symlink_metadata(source)
            .await
            .map_err(|e| format!("attached file [{}] is missing: {e}", att.label))?;
        if !meta.is_file() || meta.len() > MAX_CHAT_ATTACHMENT_BYTES as u64 {
            return Err(format!(
                "attached file [{}] is not a regular file of at most {MAX_CHAT_ATTACHMENT_BYTES} bytes",
                att.label
            ));
        }
        let bytes = tokio::fs::read(source)
            .await
            .map_err(|e| format!("attached file [{}] cannot be read: {e}", att.label))?;
        let Some(name) = source.file_name() else {
            return Err(format!("attached file [{}] has no file name", att.label));
        };
        let dest = dir.join(name);
        if let Ok(existing) = tokio::fs::symlink_metadata(&dest).await {
            if existing.is_dir() {
                return Err(format!("`{}` is a folder", dest.display()));
            }
            tokio::fs::remove_file(&dest)
                .await
                .map_err(|e| format!("cannot replace `{}`: {e}", dest.display()))?;
        }
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&dest)
            .await
            .map_err(|e| format!("cannot write `{}`: {e}", dest.display()))?;
        file.write_all(&bytes)
            .await
            .map_err(|e| format!("cannot write `{}`: {e}", dest.display()))?;
        file.flush()
            .await
            .map_err(|e| format!("cannot write `{}`: {e}", dest.display()))?;
        att.path = dest;
    }
    Ok(())
}

/// The note that an earlier user message in the API history had attached files. The images
/// go to the provider only with the message they were attached to.
pub(crate) fn history_note(attachments: &[ChatAttachment]) -> Option<String> {
    if attachments.is_empty() {
        return None;
    }
    let list = attachments
        .iter()
        .map(|a| {
            format!(
                "{} ({}, {})",
                a.token(),
                a.mime,
                bs_proto::human_size(a.size)
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    Some(format!(
        "(Attached to this message: {list}. Not shown again.)"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn att(label: &str) -> ChatAttachment {
        ChatAttachment {
            id: bs_proto::new_attachment_id(),
            label: label.to_owned(),
            mime: "image/png".to_owned(),
            size: 2048,
            name: None,
        }
    }

    #[test]
    fn stored_paths_come_from_checked_ids() {
        let session = SessionId::new("sess_01jzabc");
        let a = att("image 1");
        let found =
            stored_turn_attachments(Path::new("/home/bs"), &session, std::slice::from_ref(&a))
                .unwrap_or_default();
        assert_eq!(found.len(), 1);
        assert_eq!(
            found[0].path,
            Path::new("/home/bs/attachments/sess_01jzabc").join(format!("{}.png", a.id))
        );
        let mut bad = a.clone();
        bad.id = "att_../../x".to_owned();
        assert!(stored_turn_attachments(Path::new("/h"), &session, &[bad]).is_err());
        assert!(stored_turn_attachments(Path::new("/h"), &SessionId::new("../x"), &[a]).is_err());
    }

    #[tokio::test]
    async fn copies_land_in_the_session_tmp_and_planted_links_are_not_followed(
    ) -> anyhow::Result<()> {
        let home = tempfile::tempdir()?;
        let tmp = tempfile::tempdir()?;
        let outside = tempfile::tempdir()?;
        let session = SessionId::new("sess_01jzabc");
        let a = att("image 1");
        let stored_dir = AppPaths::new(home.path()).session_attachments_dir(&session)?;
        std::fs::create_dir_all(&stored_dir)?;
        std::fs::write(
            stored_dir.join(format!("{}.png", a.id)),
            b"\x89PNG\r\n\x1a\nDATA",
        )?;

        // The agent replaced the copy folder with a link to another folder, and a later turn
        // finds a link at the copy's own path.
        std::os::unix::fs::symlink(outside.path(), tmp.path().join("attachments"))?;
        let mut turn = stored_turn_attachments(home.path(), &session, std::slice::from_ref(&a))
            .map_err(anyhow::Error::msg)?;
        copy_into_session_tmp(&mut turn, tmp.path())
            .await
            .map_err(anyhow::Error::msg)?;
        assert_eq!(
            turn[0].path,
            tmp.path().join("attachments").join(format!("{}.png", a.id))
        );
        assert_eq!(std::fs::read(&turn[0].path)?, b"\x89PNG\r\n\x1a\nDATA");
        assert_eq!(std::fs::read_dir(outside.path())?.count(), 0);

        let victim = outside.path().join("victim.txt");
        std::fs::write(&victim, b"keep")?;
        std::fs::remove_file(&turn[0].path)?;
        std::os::unix::fs::symlink(&victim, &turn[0].path)?;
        let mut again =
            stored_turn_attachments(home.path(), &session, &[a]).map_err(anyhow::Error::msg)?;
        copy_into_session_tmp(&mut again, tmp.path())
            .await
            .map_err(anyhow::Error::msg)?;
        assert_eq!(std::fs::read(&victim)?, b"keep");
        assert!(!std::fs::symlink_metadata(&again[0].path)?
            .file_type()
            .is_symlink());
        Ok(())
    }

    #[tokio::test]
    async fn a_missing_file_fails_the_copy() -> anyhow::Result<()> {
        let home = tempfile::tempdir()?;
        let tmp = tempfile::tempdir()?;
        let mut turn =
            stored_turn_attachments(home.path(), &SessionId::new("sess_x1"), &[att("image 2")])
                .map_err(anyhow::Error::msg)?;
        let err = copy_into_session_tmp(&mut turn, tmp.path())
            .await
            .err()
            .unwrap_or_default();
        assert!(err.contains("[image 2]"), "{err}");
        Ok(())
    }

    #[test]
    fn history_notes_list_the_files() {
        assert_eq!(history_note(&[]), None);
        assert_eq!(
            history_note(&[att("image 1"), att("image 2")]).as_deref(),
            Some(
                "(Attached to this message: [image 1] (image/png, 2 KB), [image 2] (image/png, 2 KB). Not shown again.)"
            )
        );
    }
}
