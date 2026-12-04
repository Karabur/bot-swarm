//! Trust-boundary tests for the Core-owned `core-settings` window (sandbox deny list and CLI
//! run mode, `SEC-U2`). Headless: `TempDir`, no OS windows, no real `~/.bot-swarm`.

use anyhow::Result;
use bs_desktop::ipc_commands::{classify_ipc_caller, IpcCaller};
use bs_desktop::settings_commands::{
    sandbox_check_path_impl, sandbox_deny_add_impl, sandbox_deny_remove_impl,
    sandbox_set_cli_mode_impl, sandbox_settings_get_impl, sandbox_tree_children_impl,
    SandboxDenyInput,
};
use bs_desktop::state::{AckTestExecutor, DesktopHostState};
use bs_desktop::trusted_ui::touchid_macos::MockBiometricVerifier;
use bs_desktop::trusted_ui::TRUSTED_WINDOW_SETTINGS;
use bs_desktop::DesktopError;
use bs_proto::CliMode;
use bs_runtime::sandbox_policy::{AUDIT_CLI_MODE_SET, AUDIT_DENY_ADD, AUDIT_DENY_REMOVE};
use bs_storage::AppPaths;
use std::sync::Arc;
use tempfile::TempDir;

async fn new_state(tmp: &TempDir) -> Result<DesktopHostState> {
    let paths = AppPaths::new(tmp.path().join("bshome"));
    let sdk_dir = tmp.path().join("sdk-dist");
    std::fs::create_dir_all(&sdk_dir)?;
    Ok(DesktopHostState::init_with_deps(
        paths,
        sdk_dir,
        Arc::new(AckTestExecutor),
        Arc::new(MockBiometricVerifier::allow()),
    )
    .await?)
}

fn is_untrusted(err: &DesktopError) -> bool {
    matches!(err, DesktopError::UntrustedWindowCaller { .. })
}

#[tokio::test]
async fn only_the_core_settings_window_reads_or_changes_the_sandbox_policy() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = new_state(&tmp).await?;
    assert!(matches!(
        classify_ipc_caller(&state, TRUSTED_WINDOW_SETTINGS),
        IpcCaller::TrustedWindow { .. }
    ));

    for label in [
        "main-skin",
        "core-audit",
        "core-approval",
        "core-palette",
        "popup",
    ] {
        let input = SandboxDenyInput {
            path: "~/.kube".to_owned(),
            note: None,
        };
        assert!(is_untrusted(
            &sandbox_settings_get_impl(&state, label).await.unwrap_err()
        ));
        assert!(is_untrusted(
            &sandbox_deny_add_impl(&state, label, input)
                .await
                .unwrap_err()
        ));
        assert!(is_untrusted(
            &sandbox_deny_remove_impl(&state, label, "~/.kube")
                .await
                .unwrap_err()
        ));
        assert!(is_untrusted(
            &sandbox_check_path_impl(&state, label, "~/.ssh")
                .await
                .unwrap_err()
        ));
        assert!(is_untrusted(
            &sandbox_set_cli_mode_impl(&state, label, "cli_default")
                .await
                .unwrap_err()
        ));
        for path in [None, Some("~")] {
            assert!(is_untrusted(
                &sandbox_tree_children_impl(&state, label, path)
                    .await
                    .unwrap_err()
            ));
        }
    }
    // Nothing changed through the rejected calls.
    assert!(state
        .db
        .audit()
        .list_audit_logs(None, Some(AUDIT_DENY_REMOVE))
        .await?
        .is_empty());
    assert_eq!(
        state.db.sandbox_policy().cli_mode_default().await?,
        CliMode::FullAccess
    );
    Ok(())
}

#[tokio::test]
async fn core_settings_window_manages_the_deny_list_and_mode_with_audit() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = new_state(&tmp).await?;
    let win = TRUSTED_WINDOW_SETTINGS;

    let view = sandbox_settings_get_impl(&state, win).await?;
    assert!(view.policy.core.iter().any(|c| c.path.ends_with(".ssh")));
    assert!(view.policy.core.iter().all(|c| !c.reason.is_empty()));
    assert!(view.policy.user.iter().any(|u| u.path == "~/.kube"));
    assert_eq!(view.policy.cli_mode_default, CliMode::FullAccess);

    let added = sandbox_deny_add_impl(
        &state,
        win,
        SandboxDenyInput {
            path: "~/clients/acme/".to_owned(),
            note: Some("NDA".to_owned()),
        },
    )
    .await?;
    assert_eq!(added.path, "~/clients/acme");
    assert_eq!(added.origin, "user");
    assert!(
        sandbox_check_path_impl(&state, win, "~/clients/acme/plan.md")
            .await?
            .denied
    );
    assert!(sandbox_deny_add_impl(
        &state,
        win,
        SandboxDenyInput {
            path: "/".to_owned(),
            note: None,
        },
    )
    .await
    .is_err());

    assert!(sandbox_deny_remove_impl(&state, win, "~/.kube").await?);
    assert!(!sandbox_deny_remove_impl(&state, win, "~/.kube").await?);
    assert!(
        !sandbox_check_path_impl(&state, win, "~/.kube/config")
            .await?
            .denied
    );
    assert!(
        sandbox_check_path_impl(&state, win, "~/.ssh/id_rsa")
            .await?
            .denied
    );

    // The tree: the home folder is a root, and a denied folder is never listed.
    let roots = sandbox_tree_children_impl(&state, win, None).await?;
    assert!(roots.path.is_none());
    if std::env::var_os("HOME").is_some() {
        assert!(roots.children.iter().any(|n| n.name == "~"));
    }
    let err = sandbox_tree_children_impl(&state, win, Some("~/.ssh"))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("not listed"), "{err}");
    assert!(sandbox_tree_children_impl(&state, win, Some("relative"))
        .await
        .is_err());

    assert!(sandbox_set_cli_mode_impl(&state, win, "yolo")
        .await
        .is_err());
    assert_eq!(
        sandbox_set_cli_mode_impl(&state, win, "cli_default").await?,
        CliMode::CliDefault
    );

    let audit = state.db.audit().list_audit_logs(None, None).await?;
    for kind in [AUDIT_DENY_ADD, AUDIT_DENY_REMOVE, AUDIT_CLI_MODE_SET] {
        let row = audit
            .iter()
            .find(|r| r.action_kind == kind)
            .ok_or_else(|| anyhow::anyhow!("missing audit row {kind}"))?;
        assert_eq!(row.actor, "trusted_window:core-settings");
    }
    Ok(())
}
