//! Upstream PRs: a skin can only queue one; the trusted approval panel submits it with the
//! stored GitHub token (`T5.6`, `SEC-U1`).

use anyhow::Result;
use axum::extract::{Path as AxPath, State as AxState};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};
use bs_desktop::ipc_commands::UpstreamPrSubmitInput;
use bs_desktop::ipc_commands::MAIN_SKIN_WINDOW_LABEL;
use bs_desktop::state::{AckTestExecutor, DesktopHostState};
use bs_desktop::trusted_ui::touchid_macos::MockBiometricVerifier;
use bs_desktop::trusted_ui::TRUSTED_WINDOW_ACCESS;
use bs_desktop::upstream_pr_commands::{
    upstream_pr_queue_impl, upstream_pr_resolve_impl, upstream_pr_status_impl,
    upstream_prs_pending_impl, UpstreamPrState,
};
use bs_desktop::DesktopError;
use bs_storage::AppPaths;
use bs_vault::{GithubTokenStore, SshKeyScope};
use std::fs;
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use zeroize::Zeroizing;

const TOKEN: &str = "ghp_stored_global_token_0123456789";

fn record(seen: &Arc<Mutex<Vec<String>>>, headers: &HeaderMap, what: String) {
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    seen.lock().expect("lock").push(format!("{what} [{auth}]"));
}

/// A fake GitHub API: records the token it saw and each call, and answers like GitHub.
async fn fake_github() -> Result<(String, Arc<Mutex<Vec<String>>>)> {
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let app = Router::new()
        .route(
            "/user",
            get(|AxState(s): AxState<Arc<Mutex<Vec<String>>>>, h: HeaderMap| async move {
                record(&s, &h, "GET /user".to_owned());
                Json(serde_json::json!({ "login": "alice" }))
            }),
        )
        .route(
            "/repos/{owner}/{repo}/forks",
            post(|AxState(s): AxState<Arc<Mutex<Vec<String>>>>, h: HeaderMap| async move {
                record(&s, &h, "POST forks".to_owned());
                Json(serde_json::json!({}))
            }),
        )
        .route(
            "/repos/{owner}/{repo}/git/ref/heads/{branch}",
            get(|| async { Json(serde_json::json!({ "object": { "sha": "base1" } })) }),
        )
        .route(
            "/repos/{owner}/{repo}/git/commits/{sha}",
            get(|| async { Json(serde_json::json!({ "tree": { "sha": "tree1" } })) }),
        )
        .route(
            "/repos/{owner}/{repo}/git/blobs",
            post(|AxState(s): AxState<Arc<Mutex<Vec<String>>>>, h: HeaderMap, body: String| async move {
                record(&s, &h, format!("POST blob {body}"));
                Json(serde_json::json!({ "sha": "blob1" }))
            }),
        )
        .route(
            "/repos/{owner}/{repo}/git/trees",
            post(|| async { Json(serde_json::json!({ "sha": "tree2" })) }),
        )
        .route(
            "/repos/{owner}/{repo}/git/commits",
            post(|| async { Json(serde_json::json!({ "sha": "commit2" })) }),
        )
        .route(
            "/repos/{owner}/{repo}/git/refs",
            post(|| async { Json(serde_json::json!({})) }),
        )
        .route(
            "/repos/{owner}/{repo}/pulls",
            post(
                |AxState(s): AxState<Arc<Mutex<Vec<String>>>>,
                 h: HeaderMap,
                 AxPath((owner, repo)): AxPath<(String, String)>| async move {
                    record(&s, &h, format!("POST pulls {owner}/{repo}"));
                    Json(serde_json::json!({
                        "number": 17,
                        "html_url": format!("https://github.com/{owner}/{repo}/pull/17"),
                    }))
                },
            ),
        )
        .with_state(Arc::clone(&seen));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((base, seen))
}

async fn new_state(tmp: &TempDir) -> Result<DesktopHostState> {
    let paths = AppPaths::new(tmp.path());
    let sdk_dir = tmp.path().join("sdk-dist");
    fs::create_dir_all(&sdk_dir)?;
    // A local override with a file that holds a stored secret and a home path.
    let local = paths.packages_local_dir().join("acme.notes");
    fs::create_dir_all(&local)?;
    fs::write(
        local.join("manifest.toml"),
        "id = \"acme.notes\"\nname = \"Notes\"\nkind = \"skin\"\nversion = \"1.0.1\"\napi_version = 1\nentry = \"index.html\"\n",
    )?;
    fs::write(
        local.join("index.html"),
        format!("<html>key={TOKEN} at /Users/alice/notes</html>"),
    )?;
    Ok(DesktopHostState::init_with_deps(
        paths,
        sdk_dir,
        Arc::new(AckTestExecutor),
        Arc::new(MockBiometricVerifier::allow()),
    )
    .await?)
}

fn input() -> UpstreamPrSubmitInput {
    UpstreamPrSubmitInput {
        package_id: "acme.notes".to_owned(),
        upstream_owner: "acme".to_owned(),
        upstream_repo: "packages".to_owned(),
        base_branch: "main".to_owned(),
        branch_name: "contrib/acme.notes".to_owned(),
        title: "Better notes".to_owned(),
        body: "Small fix".to_owned(),
    }
}

#[tokio::test]
async fn a_queued_pr_is_sent_only_after_approval_with_the_stored_token() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = new_state(&tmp).await?;
    let (api, seen) = fake_github().await?;
    state.upstream_prs.set_api_base_for_tests(Some(api));
    GithubTokenStore::new(Arc::clone(state.providers.store()))
        .set(&SshKeyScope::Global, Zeroizing::new(TOKEN.to_owned()))?;

    // Any window (a skin) may queue; nothing is sent yet.
    let queued = upstream_pr_queue_impl(&state, input()).await?;
    assert_eq!(queued.state, UpstreamPrState::AwaitingApproval);
    assert_eq!(queued.file_count, 2);
    assert!(queued.redaction_count >= 2, "{queued:?}");
    assert!(seen.lock().expect("lock").is_empty());

    // Only the approval panel reads the content or decides.
    assert!(matches!(
        upstream_prs_pending_impl(&state, "core-approval"),
        Err(DesktopError::UntrustedWindowCaller { .. })
    ));
    assert!(matches!(
        upstream_pr_resolve_impl(&state, TRUSTED_WINDOW_ACCESS, &queued.request_id, true).await,
        Err(DesktopError::UntrustedWindowCaller { .. })
    ));
    let pending = upstream_prs_pending_impl(&state, MAIN_SKIN_WINDOW_LABEL)?;
    assert_eq!(pending.len(), 1);
    let content = serde_json::to_string(&pending[0].request)?;
    assert!(!content.contains(TOKEN), "the secret was not removed");
    assert!(
        !content.contains("/Users/alice"),
        "the home path was not removed"
    );

    // Submit: the stored token goes to GitHub, the PR is opened.
    let done =
        upstream_pr_resolve_impl(&state, MAIN_SKIN_WINDOW_LABEL, &queued.request_id, true).await?;
    assert_eq!(
        done.state,
        UpstreamPrState::Submitted {
            pr_number: 17,
            pr_url: "https://github.com/acme/packages/pull/17".to_owned()
        }
    );
    let calls = seen.lock().expect("lock").clone();
    assert!(
        calls
            .iter()
            .all(|c| c.ends_with(&format!("[token {TOKEN}]"))
                || c.ends_with(&format!("[Bearer {TOKEN}]"))),
        "{calls:?}"
    );
    assert!(calls
        .iter()
        .any(|c| c.starts_with("POST pulls acme/packages")));
    // The committed file content never holds the secret (the header part is not content).
    assert!(calls
        .iter()
        .filter(|c| c.starts_with("POST blob"))
        .all(|c| !c.split(" [").next().unwrap_or_default().contains(TOKEN)));
    // The skin sees the result, and the request cannot be decided twice.
    assert_eq!(
        upstream_pr_status_impl(&state, &queued.request_id)?.state,
        done.state
    );
    assert!(
        upstream_pr_resolve_impl(&state, MAIN_SKIN_WINDOW_LABEL, &queued.request_id, true)
            .await
            .is_err()
    );
    assert!(upstream_prs_pending_impl(&state, MAIN_SKIN_WINDOW_LABEL)?.is_empty());

    // Discard sends nothing.
    let before = seen.lock().expect("lock").len();
    let second = upstream_pr_queue_impl(&state, input()).await?;
    let discarded =
        upstream_pr_resolve_impl(&state, MAIN_SKIN_WINDOW_LABEL, &second.request_id, false).await?;
    assert_eq!(discarded.state, UpstreamPrState::Discarded);
    assert_eq!(seen.lock().expect("lock").len(), before);
    Ok(())
}
