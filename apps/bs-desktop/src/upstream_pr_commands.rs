//! Upstream pull requests of local overrides (`T5.6`, `FR-U12`), approved in the trusted window.
//!
//! A skin may only *queue* a PR: Core sanitizes the override (secrets, keys, e-mail addresses
//! and home paths removed) and keeps the request in memory. Nothing is sent and no token is
//! read until the user presses *Submit* in the Core approval window. Then Core uses the GitHub
//! token stored for all Bots (`github.token.global`), or else the user's own `gh` login, and
//! opens the PR over HTTPS. A skin never sees a token; it sees only the request state.
//!
//! Queued requests live in memory: a restart drops the ones not yet submitted.

use std::sync::Mutex;

use bs_plugins::{GitHubPrClient, RedactionFinding, UpstreamPrRequest};
use bs_storage::NewAuditLog;
use bs_vault::{GithubTokenStore, SshKeyScope};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, State, WebviewWindow};
use zeroize::Zeroizing;

use crate::error::{DesktopError, Result};
use crate::ipc_commands::{
    ensure_trusted_approval_caller, prepare_upstream_pr, UpstreamPrSubmitInput,
};
use crate::state::DesktopHostState;
use crate::trusted_ui::approval_window::open_or_focus_approval_window;

/// Audit action for a submitted or discarded upstream PR.
pub const AUDIT_UPSTREAM_PR: &str = "package.upstream_pr";

/// Where a queued PR is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum UpstreamPrState {
    AwaitingApproval,
    Submitted { pr_number: u64, pr_url: String },
    Failed { error: String },
    Discarded,
}

/// A queued PR as the trusted approval window shows it (sanitized content only).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpstreamPrReview {
    pub request_id: String,
    pub package_id: String,
    pub request: UpstreamPrRequest,
    pub redactions: Vec<RedactionFinding>,
    pub created_at_ms: i64,
    #[serde(flatten)]
    pub state: UpstreamPrState,
}

/// What a skin may know about its queued PR.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpstreamPrStatus {
    pub request_id: String,
    pub package_id: String,
    pub file_count: usize,
    pub redaction_count: usize,
    #[serde(flatten)]
    pub state: UpstreamPrState,
}

impl From<&UpstreamPrReview> for UpstreamPrStatus {
    fn from(review: &UpstreamPrReview) -> Self {
        Self {
            request_id: review.request_id.clone(),
            package_id: review.package_id.clone(),
            file_count: review.request.files.len(),
            redaction_count: review.redactions.len(),
            state: review.state.clone(),
        }
    }
}

/// Queued PRs of this app run, plus a test hook for the GitHub API address.
#[derive(Debug, Default)]
pub struct UpstreamPrQueue {
    items: Mutex<Vec<UpstreamPrReview>>,
    api_base_override: Mutex<Option<String>>,
}

impl UpstreamPrQueue {
    /// Test hook: send PRs to this API base instead of `https://api.github.com`.
    #[doc(hidden)]
    pub fn set_api_base_for_tests(&self, base: Option<String>) {
        *self
            .api_base_override
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = base;
    }

    fn find(&self, request_id: &str) -> Option<UpstreamPrReview> {
        self.items
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .find(|r| r.request_id == request_id)
            .cloned()
    }

    fn set_state(&self, request_id: &str, state: UpstreamPrState) {
        if let Some(item) = self
            .items
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter_mut()
            .find(|r| r.request_id == request_id)
        {
            item.state = state;
        }
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
}

/// Sanitizes and queues a PR for the user's approval. Any window may call it; it sends nothing.
pub async fn upstream_pr_queue_impl(
    state: &DesktopHostState,
    input: UpstreamPrSubmitInput,
) -> Result<UpstreamPrStatus> {
    let package_id = input.package_id.clone();
    let prepared = prepare_upstream_pr(state, input).await?;
    if prepared.sanitized_request.files.is_empty() {
        return Err(DesktopError::Access(
            "The local override has no text files to propose.".to_owned(),
        ));
    }
    let review = UpstreamPrReview {
        request_id: ulid::Ulid::new().to_string(),
        package_id,
        request: prepared.sanitized_request,
        redactions: prepared.redactions,
        created_at_ms: now_ms(),
        state: UpstreamPrState::AwaitingApproval,
    };
    let status = UpstreamPrStatus::from(&review);
    state
        .upstream_prs
        .items
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .push(review);
    Ok(status)
}

/// The state of a queued PR (no content, no token).
pub fn upstream_pr_status_impl(
    state: &DesktopHostState,
    request_id: &str,
) -> Result<UpstreamPrStatus> {
    state
        .upstream_prs
        .find(request_id)
        .map(|r| UpstreamPrStatus::from(&r))
        .ok_or_else(|| DesktopError::NotFound(format!("upstream PR request `{request_id}`")))
}

/// PRs that wait for the user's decision, with their full sanitized content. Trusted window only.
pub fn upstream_prs_pending_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
) -> Result<Vec<UpstreamPrReview>> {
    ensure_trusted_approval_caller(caller_window_label)?;
    Ok(state
        .upstream_prs
        .items
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .filter(|r| r.state == UpstreamPrState::AwaitingApproval)
        .cloned()
        .collect())
}

/// The token Core uses for an upstream PR: the one stored for all Bots, else the user's `gh`.
fn resolve_github_token(state: &DesktopHostState) -> Result<Zeroizing<String>> {
    if let Some(tokens) = &state.github_tokens {
        if tokens.has(&SshKeyScope::Global).unwrap_or(false) {
            return Ok(tokens.token(&GithubTokenStore::secret_name(&SshKeyScope::Global))?);
        }
    }
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let search_path = bs_runtime::default_search_path(home.as_deref());
    let gh = bs_runtime::find_executable("gh", &search_path).ok_or_else(|| {
        DesktopError::Access(
            "No GitHub token: store one for all Bots in Access & Security, or sign in \
                 with `gh auth login`."
                .to_owned(),
        )
    })?;
    Ok(bs_vault::read_user_gh_token(&gh)?)
}

/// Submits (`submit = true`) or discards a queued PR. Trusted approval window only.
pub async fn upstream_pr_resolve_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    request_id: &str,
    submit: bool,
) -> Result<UpstreamPrStatus> {
    ensure_trusted_approval_caller(caller_window_label)?;
    let review = state
        .upstream_prs
        .find(request_id)
        .ok_or_else(|| DesktopError::NotFound(format!("upstream PR request `{request_id}`")))?;
    if review.state != UpstreamPrState::AwaitingApproval {
        return Err(DesktopError::Access(
            "This pull request was already decided.".to_owned(),
        ));
    }
    let new_state = if submit {
        let outcome = async {
            let token = resolve_github_token(state)?;
            let api_base = state
                .upstream_prs
                .api_base_override
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone();
            let client = match api_base {
                Some(base) => GitHubPrClient::with_base_urls_and_transport(
                    base.clone(),
                    base,
                    std::sync::Arc::new(bs_vault::ReqwestTransport::new()?),
                ),
                None => GitHubPrClient::new()?,
            };
            Ok::<_, DesktopError>(client.submit_pr_over_https(&token, &review.request).await?)
        }
        .await;
        match outcome {
            Ok(result) => UpstreamPrState::Submitted {
                pr_number: result.pr_number,
                pr_url: result.pr_url,
            },
            // The token is never in the message: the PR client reports API errors only.
            Err(err) => UpstreamPrState::Failed {
                error: state.scrubber.current().scrub_str(&err.to_string()),
            },
        }
    } else {
        UpstreamPrState::Discarded
    };
    state.upstream_prs.set_state(request_id, new_state.clone());
    state
        .db
        .audit()
        .insert_audit_log(&NewAuditLog {
            timestamp_ms: now_ms(),
            actor: "user".to_owned(),
            action_kind: AUDIT_UPSTREAM_PR.to_owned(),
            target: format!(
                "{}/{}:{}",
                review.request.upstream_owner, review.request.upstream_repo, review.package_id
            ),
            decision: match &new_state {
                UpstreamPrState::Submitted { .. } => "allow",
                UpstreamPrState::Failed { .. } => "failed",
                _ => "deny",
            }
            .to_owned(),
            details: serde_json::to_value(&new_state).unwrap_or_default(),
        })
        .await?;
    upstream_pr_status_impl(state, request_id)
}

/// Queues a PR for approval and brings up the approval window. Any window may call it.
#[tauri::command(rename_all = "snake_case")]
pub async fn package_submit_upstream_pr(
    app: AppHandle,
    state: State<'_, DesktopHostState>,
    input: UpstreamPrSubmitInput,
) -> Result<UpstreamPrStatus> {
    let status = upstream_pr_queue_impl(state.inner(), input).await?;
    if let Err(err) = open_or_focus_approval_window(&app) {
        tracing::warn!(error = %err, "could not open the approval window");
    }
    Ok(status)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn package_upstream_pr_status(
    state: State<'_, DesktopHostState>,
    request_id: String,
) -> Result<UpstreamPrStatus> {
    upstream_pr_status_impl(state.inner(), &request_id)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn upstream_prs_pending(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
) -> Result<Vec<UpstreamPrReview>> {
    upstream_prs_pending_impl(state.inner(), window.label())
}

#[tauri::command(rename_all = "snake_case")]
pub async fn upstream_pr_resolve(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    request_id: String,
    submit: bool,
) -> Result<UpstreamPrStatus> {
    upstream_pr_resolve_impl(state.inner(), window.label(), &request_id, submit).await
}
