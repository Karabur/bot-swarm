//! View model of a package change request in the approval panel (`T6.4`, `SEC-S3`). The panel
//! window itself is [`crate::approval_panel`].

use crate::trusted_ui::touchid_macos::requires_biometric_confirmation;
use bs_plugins::PermissionDelta;
use bs_storage::ChangeRequestRecord;
use serde::Serialize;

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
