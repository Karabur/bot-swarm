//! Isolated `core-approval://` window spawning and pending approval view models (`T6.4`, `SEC-S3`).

use crate::error::Result;
use crate::trusted_ui::touchid_macos::requires_biometric_confirmation;
use crate::trusted_ui::TRUSTED_WINDOW_APPROVAL;
use bs_plugins::PermissionDelta;
use bs_storage::ChangeRequestRecord;
use serde::Serialize;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};

/// Serializable view model rendered by `trusted-assets/approval.html`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ApprovalQueueItem {
    pub req_id: String,
    pub target_package_id: String,
    pub rationale: String,
    pub diff_text: String,
    pub permission_delta: PermissionDelta,
    pub requires_touchid: bool,
    pub bot_id: Option<String>,
    pub session_id: Option<String>,
    pub created_at_ms: i64,
}

/// Converts a persisted [`ChangeRequestRecord`] into an [`ApprovalQueueItem`].
pub fn build_approval_queue_item(rec: &ChangeRequestRecord) -> ApprovalQueueItem {
    let permission_delta: PermissionDelta =
        serde_json::from_value(rec.permission_delta.clone()).unwrap_or_default();
    let requires_touchid = requires_biometric_confirmation(&permission_delta, &rec.rationale);
    ApprovalQueueItem {
        req_id: rec.req_id.to_string(),
        target_package_id: rec.target_package_id.clone(),
        rationale: rec.rationale.clone(),
        diff_text: rec.diff_text.clone(),
        permission_delta,
        requires_touchid,
        bot_id: rec.bot_id.as_ref().map(ToString::to_string),
        session_id: rec.session_id.as_ref().map(ToString::to_string),
        created_at_ms: rec.created_at_ms,
    }
}

/// Opens or focuses the isolated Core-only `"core-approval"` WebView window.
pub fn open_or_focus_approval_window(app: &AppHandle) -> Result<()> {
    if let Some(existing) = app.get_webview_window(TRUSTED_WINDOW_APPROVAL) {
        let _ = existing.show();
        let _ = existing.set_focus();
        return Ok(());
    }

    let url: tauri::Url = "core-approval://localhost/index.html"
        .parse()
        .map_err(|e: url::ParseError| crate::error::DesktopError::Tauri(e.to_string()))?;

    WebviewWindowBuilder::new(app, TRUSTED_WINDOW_APPROVAL, WebviewUrl::External(url))
        .title("Bot Swarm — Core Security Approval")
        .inner_size(780.0, 640.0)
        .min_inner_size(600.0, 480.0)
        .always_on_top(true)
        .center()
        .build()?;

    Ok(())
}
