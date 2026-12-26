//! Images attached to direct chat messages through the host commands: stored under a
//! host-made id, listed in the history, read back only from their own session.

use anyhow::Result;
use base64::Engine as _;
use bs_desktop::chat_attachments::ChatAttachmentUpload;
use bs_desktop::ipc_commands::{
    chat_attachment_get_impl, chat_history_impl, chat_image_get_impl, chat_send_message_impl,
    chat_send_message_with_attachments_impl, open_external_url_impl, validate_external_url,
    MAIN_SKIN_WINDOW_LABEL,
};
use bs_desktop::state::{AckTestExecutor, DesktopHostState};
use bs_desktop::trusted_ui::touchid_macos::MockBiometricVerifier;
use bs_desktop::DesktopError;
use bs_storage::AppPaths;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";

fn png_upload(label: &str) -> ChatAttachmentUpload {
    ChatAttachmentUpload {
        name: Some("screenshot.png".to_owned()),
        mime: "image/png".to_owned(),
        bytes_base64: base64::engine::general_purpose::STANDARD.encode(PNG),
        label: Some(label.to_owned()),
    }
}

async fn host(tmp: &TempDir) -> Result<DesktopHostState> {
    let sdk_dir = tmp.path().join("sdk-dist");
    std::fs::create_dir_all(&sdk_dir)?;
    Ok(DesktopHostState::init_with_deps(
        AppPaths::new(tmp.path()),
        sdk_dir,
        Arc::new(AckTestExecutor),
        Arc::new(MockBiometricVerifier::allow()),
    )
    .await?)
}

#[tokio::test]
async fn an_image_only_message_is_stored_listed_and_read_back() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = host(&tmp).await?;

    let sent = chat_send_message_with_attachments_impl(
        &state,
        Some("bot_a".to_owned()),
        None,
        None,
        String::new(),
        vec![png_upload("image 2")],
    )
    .await?;
    let history = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let h = chat_history_impl(&state, Some("bot_a".to_owned()), None, None, None).await?;
            if h.messages.len() >= 2 {
                return Ok::<_, DesktopError>(h);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await??;
    let user = &history.messages[0];
    assert_eq!(user.sender_kind, "user");
    assert_eq!(user.body, "");
    assert_eq!(user.attachments.len(), 1);
    let att = &user.attachments[0];
    assert!(bs_proto::is_valid_attachment_id(&att.id));
    assert_eq!(att.label, "image 2");
    assert_eq!(att.mime, "image/png");
    assert_eq!(att.size, PNG.len() as u64);
    assert_eq!(att.name.as_deref(), Some("screenshot.png"));
    let stored = AppPaths::new(tmp.path())
        .session_attachments_dir(&sent.session_id)?
        .join(format!("{}.png", att.id));
    assert_eq!(std::fs::read(&stored)?, PNG);

    let data =
        chat_attachment_get_impl(&state, sent.session_id.to_string(), att.id.clone()).await?;
    assert_eq!(data.mime, "image/png");
    assert!(data.data_url.starts_with("data:image/png;base64,"));

    // Another chat session cannot read it, and malformed ids are refused.
    let other = chat_send_message_impl(
        &state,
        Some("bot_b".to_owned()),
        None,
        None,
        "hi".to_owned(),
    )
    .await?;
    assert!(
        chat_attachment_get_impl(&state, other.session_id.to_string(), att.id.clone())
            .await
            .is_err()
    );
    for bad in ["../state.db", "att_x", "att_../../../etc/passwd"] {
        assert!(
            chat_attachment_get_impl(&state, sent.session_id.to_string(), bad.to_owned())
                .await
                .is_err(),
            "{bad}"
        );
    }
    assert!(
        chat_attachment_get_impl(&state, "sess_missing".to_owned(), att.id.clone())
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn refused_uploads_leave_no_session_and_no_file() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = host(&tmp).await?;
    let mut svg = png_upload("image 1");
    svg.mime = "image/svg+xml".to_owned();
    let mut fake = png_upload("image 1");
    fake.bytes_base64 = base64::engine::general_purpose::STANDARD.encode(b"<svg/>");
    for bad in [
        vec![svg],
        vec![fake],
        (1..=9).map(|n| png_upload(&format!("image {n}"))).collect(),
    ] {
        let err = chat_send_message_with_attachments_impl(
            &state,
            Some("bot_a".to_owned()),
            None,
            None,
            "look".to_owned(),
            bad,
        )
        .await
        .expect_err("a bad upload must be refused");
        assert!(matches!(err, DesktopError::InvalidArgument(_)), "{err:?}");
    }
    let history = chat_history_impl(&state, Some("bot_a".to_owned()), None, None, None).await?;
    assert!(history.session_id.is_none(), "no session was started");
    assert!(!AppPaths::new(tmp.path()).attachments_dir().exists());

    // Neither text nor images: still refused.
    let err = chat_send_message_with_attachments_impl(
        &state,
        Some("bot_a".to_owned()),
        None,
        None,
        "  ".to_owned(),
        Vec::new(),
    )
    .await
    .expect_err("an empty message must be refused");
    assert!(matches!(err, DesktopError::InvalidArgument(_)));
    Ok(())
}

#[tokio::test]
async fn chat_image_get_resolves_local_images_and_blocks_denied_or_non_image_files() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = host(&tmp).await?;

    // Relative image inside default_workdir succeeds for main-skin.
    let workdir = state.paths.default_workdir();
    std::fs::create_dir_all(&workdir)?;
    let rel_png = workdir.join("chart.png");
    std::fs::write(&rel_png, PNG)?;

    let got = chat_image_get_impl(
        &state,
        MAIN_SKIN_WINDOW_LABEL,
        "./chart.png".to_owned(),
        None,
        None,
    )
    .await?;
    assert_eq!(got.mime, "image/png");
    assert!(got.data_url.starts_with("data:image/png;base64,"));
    assert_eq!(got.size, PNG.len() as u64);

    // file:// URL to an absolute PNG succeeds.
    let abs_tmp = TempDir::new()?;
    let shot = abs_tmp.path().join("shot.png");
    std::fs::write(&shot, PNG)?;
    let file_url = url::Url::from_file_path(&shot).unwrap().to_string();
    let got_url = chat_image_get_impl(&state, MAIN_SKIN_WINDOW_LABEL, file_url, None, None).await?;
    assert_eq!(got_url.mime, "image/png");

    // Unknown window caller is refused.
    let err = chat_image_get_impl(
        &state,
        "evil-popup",
        shot.to_string_lossy().into_owned(),
        None,
        None,
    )
    .await
    .expect_err("unknown window must be refused");
    assert!(matches!(err, DesktopError::UntrustedWindowCaller { .. }));

    // Non-image file (even with .png extension) is refused.
    let fake_png = abs_tmp.path().join("fake.png");
    std::fs::write(&fake_png, b"secret=123")?;
    let err = chat_image_get_impl(
        &state,
        MAIN_SKIN_WINDOW_LABEL,
        fake_png.to_string_lossy().into_owned(),
        None,
        None,
    )
    .await
    .expect_err("non-image file must be refused");
    assert!(matches!(err, DesktopError::InvalidArgument(_)));

    // File inside denied Bot Swarm vault directory (even with valid PNG bytes) is refused.
    let vault_dir = state.paths.vault_dir();
    std::fs::create_dir_all(&vault_dir)?;
    let vault_png = vault_dir.join("leak.png");
    std::fs::write(&vault_png, PNG)?;
    let err = chat_image_get_impl(
        &state,
        MAIN_SKIN_WINDOW_LABEL,
        vault_png.to_string_lossy().into_owned(),
        None,
        None,
    )
    .await
    .expect_err("vault path must be denied");
    assert!(matches!(err, DesktopError::ForbiddenPath(_)));

    Ok(())
}

#[tokio::test]
async fn external_url_validation_and_caller_checks() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = host(&tmp).await?;

    assert!(validate_external_url("https://example.com/docs?q=1").is_ok());
    assert!(validate_external_url("http://localhost:3000/app").is_ok());
    assert!(validate_external_url("mailto:team@example.com").is_ok());

    for bad in [
        "javascript:alert(1)",
        "file:///etc/passwd",
        "data:text/html,<h1>hi</h1>",
        "skin://active/index.html",
        "http://skin.localhost/active/index.html",
        "http://ipc.localhost/invoke",
        "https://example.com/\nfoo",
        "mailto:",
    ] {
        assert!(
            validate_external_url(bad).is_err(),
            "{bad} must be rejected"
        );
    }

    let err = open_external_url_impl(&state, "untrusted-window", "https://example.com/")
        .expect_err("untrusted window must be refused");
    assert!(matches!(err, DesktopError::UntrustedWindowCaller { .. }));

    Ok(())
}
