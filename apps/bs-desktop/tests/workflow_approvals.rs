//! Only the approval panel of the main skin lists or answers paused workflow steps (`T5.3`,
//! `SEC-U1`).

use anyhow::Result;
use bs_desktop::ipc_commands::MAIN_SKIN_WINDOW_LABEL;
use bs_desktop::state::{AckTestExecutor, DesktopHostState};
use bs_desktop::trusted_ui::touchid_macos::MockBiometricVerifier;
use bs_desktop::trusted_ui::TRUSTED_WINDOW_ACCESS;
use bs_desktop::workflow_approval_commands::{
    workflow_approval_resolve_impl, workflow_approvals_list_impl,
};
use bs_desktop::DesktopError;
use bs_storage::AppPaths;
use std::sync::Arc;
use tempfile::TempDir;

#[tokio::test]
async fn only_the_skin_lists_or_answers_workflow_steps() -> Result<()> {
    let tmp = TempDir::new()?;
    let paths = AppPaths::new(tmp.path().join("bshome"));
    let sdk_dir = tmp.path().join("sdk-dist");
    std::fs::create_dir_all(&sdk_dir)?;
    let state = DesktopHostState::init_with_deps(
        paths,
        sdk_dir,
        Arc::new(AckTestExecutor),
        Arc::new(MockBiometricVerifier::allow()),
    )
    .await?;

    for label in ["core-approval", TRUSTED_WINDOW_ACCESS, "core-palette"] {
        assert!(matches!(
            workflow_approvals_list_impl(&state, label).await,
            Err(DesktopError::UntrustedWindowCaller { .. })
        ));
        assert!(matches!(
            workflow_approval_resolve_impl(&state, label, "sess_x", "gate", true).await,
            Err(DesktopError::UntrustedWindowCaller { .. })
        ));
    }
    assert!(workflow_approvals_list_impl(&state, MAIN_SKIN_WINDOW_LABEL)
        .await?
        .is_empty());
    // A session with no paused run cannot be answered.
    let missing = workflow_approval_resolve_impl(
        &state,
        MAIN_SKIN_WINDOW_LABEL,
        bs_proto::SessionId::new_ulid().as_str(),
        "gate",
        true,
    )
    .await;
    assert!(missing.is_err());
    Ok(())
}
