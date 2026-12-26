//! Providers & Sign-in IPC boundary: only the trusted `core-providers` window may read status,
//! drive a sign-in, or sign out; skins can only ask Core to open the window.
//!
//! Headless: `init_with_deps` uses an in-memory secret store (never the real Keychain).

use anyhow::Result;
use bs_desktop::ipc_commands::{
    classify_ipc_caller, providers_begin_sign_in_impl, providers_cancel_impl,
    providers_open_url_impl, providers_sign_out_impl, providers_status_impl,
    providers_submit_input_impl, validate_sign_in_url, IpcCaller,
};
use bs_desktop::model_commands::{providers_models_status_impl, providers_refresh_models_impl};
use bs_desktop::state::{AckTestExecutor, DesktopHostState};
use bs_desktop::trusted_ui::touchid_macos::MockBiometricVerifier;
use bs_desktop::trusted_ui::{TRUSTED_WINDOW_AUDIT, TRUSTED_WINDOW_PROVIDERS};
use bs_desktop::DesktopError;
use bs_runtime::{ProviderId, SignInEvent, SignInStep, StepSink};
use bs_storage::{AppPaths, AuditLogQuery};
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;

async fn new_state(tmp: &TempDir) -> Result<DesktopHostState> {
    let paths = AppPaths::new(tmp.path());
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

fn collecting_sink() -> (StepSink, tokio::sync::mpsc::UnboundedReceiver<SignInEvent>) {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    (
        Arc::new(move |ev| {
            let _ = tx.send(ev);
        }),
        rx,
    )
}

async fn next_step(
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<SignInEvent>,
) -> Result<SignInStep> {
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await?
            .ok_or_else(|| anyhow::anyhow!("closed"))?;
        if !matches!(ev.step, SignInStep::Progress { .. }) {
            return Ok(ev.step);
        }
    }
}

fn untrusted(err: DesktopError) -> bool {
    matches!(err, DesktopError::UntrustedWindowCaller { .. })
}

#[tokio::test]
async fn provider_commands_are_trusted_window_only() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = new_state(&tmp).await?;
    for label in ["main-skin", TRUSTED_WINDOW_AUDIT, "evil"] {
        assert!(untrusted(
            providers_status_impl(&state, label)
                .await
                .expect_err("status")
        ));
        let (sink, _rx) = collecting_sink();
        assert!(untrusted(
            providers_begin_sign_in_impl(&state, label, "claude", "paste_token", sink)
                .expect_err("begin")
        ));
        assert!(untrusted(
            providers_submit_input_impl(&state, label, "flow_x", "v".to_owned())
                .await
                .expect_err("submit")
        ));
        assert!(untrusted(
            providers_cancel_impl(&state, label, "flow_x").expect_err("cancel")
        ));
        assert!(untrusted(
            providers_sign_out_impl(&state, label, "claude")
                .await
                .expect_err("sign out")
        ));
        assert!(untrusted(
            providers_open_url_impl(label, "https://claude.ai/").expect_err("open")
        ));
        assert!(untrusted(
            providers_models_status_impl(&state, label).expect_err("models status")
        ));
        assert!(untrusted(
            providers_refresh_models_impl(&state, label)
                .await
                .expect_err("refresh models")
        ));
    }
    let status = providers_models_status_impl(&state, TRUSTED_WINDOW_PROVIDERS)?;
    assert!(!status.providers.is_empty());
    assert!(!status.refreshing);
    assert_eq!(
        classify_ipc_caller(&state, TRUSTED_WINDOW_PROVIDERS),
        IpcCaller::TrustedWindow {
            label: TRUSTED_WINDOW_PROVIDERS.to_owned()
        }
    );
    Ok(())
}

#[tokio::test]
async fn trusted_window_signs_in_with_pasted_token_and_audits_without_secret() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = new_state(&tmp).await?;
    let token = "sk-ant-oat01-DESKTOPtest_0123456789abcdefghijkl";

    let statuses = providers_status_impl(&state, TRUSTED_WINDOW_PROVIDERS).await?;
    let ids: Vec<ProviderId> = statuses.iter().map(|s| s.provider).collect();
    assert_eq!(ids, ProviderId::ALL.to_vec());
    assert!(statuses.iter().all(|s| !s.signed_in));

    let (sink, mut rx) = collecting_sink();
    let flow = providers_begin_sign_in_impl(
        &state,
        TRUSTED_WINDOW_PROVIDERS,
        "claude",
        "paste_token",
        sink,
    )?;
    assert!(matches!(
        next_step(&mut rx).await?,
        SignInStep::NeedInput { secret: true, .. }
    ));
    providers_submit_input_impl(&state, TRUSTED_WINDOW_PROVIDERS, &flow, token.to_owned()).await?;
    assert!(matches!(next_step(&mut rx).await?, SignInStep::Done { .. }));

    let claude = providers_status_impl(&state, TRUSTED_WINDOW_PROVIDERS)
        .await?
        .into_iter()
        .find(|s| s.provider == ProviderId::Claude)
        .ok_or_else(|| anyhow::anyhow!("claude status"))?;
    assert!(claude.signed_in);
    assert!(!serde_json::to_string(&claude)?.contains(token));

    providers_sign_out_impl(&state, TRUSTED_WINDOW_PROVIDERS, "claude").await?;
    let page = state
        .db
        .audit()
        .query_audit_logs(&AuditLogQuery {
            action_kind: Some("provider.".to_owned()),
            limit: 50,
            ..AuditLogQuery::default()
        })
        .await?;
    let kinds: Vec<&str> = page.iter().map(|e| e.action_kind.as_str()).collect();
    assert!(kinds.contains(&"provider.sign_in"), "{kinds:?}");
    assert!(kinds.contains(&"provider.sign_out"), "{kinds:?}");
    for entry in &page {
        assert!(!entry.details.to_string().contains("sk-ant"));
        assert_eq!(entry.target, "provider:claude");
    }
    Ok(())
}

#[test]
fn only_plain_https_urls_can_be_opened() {
    assert!(validate_sign_in_url("https://claude.ai/oauth/authorize?code=true&state=x").is_ok());
    for bad in [
        "http://claude.ai/",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "https://user:pw@claude.ai/",
        "https://claude.ai/\n--flag",
        "-a Terminal",
    ] {
        assert!(validate_sign_in_url(bad).is_err(), "{bad}");
    }
}
