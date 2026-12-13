//! The LLM behind the Core security review of external packages ([`bs_core::PackageReviewer`]).
//!
//! The review is a single model call with no tools, made by Core: no Bot, no session, no MCP.
//! Two backends, tried in this order:
//!
//! 1. **Anthropic API key** (vault secret `anthropic`): one non-streaming `/v1/messages` call
//!    without tools, sent through the vault HTTP client. The key is leased to a session id of
//!    its own (so no agent session can use it), pinned to `api.anthropic.com`, and revoked
//!    after the call.
//! 2. **Claude CLI** with the app-owned Claude sign-in: `claude -p` in the kernel sandbox, every
//!    built-in tool off, no MCP server, the prompt on stdin, JSON output. It can write only a
//!    fresh temp folder (its config dir and `TMPDIR`); the network is open for the provider.
//!
//! Both use [`bs_core::REVIEW_MODEL`]. Any failure is an `Err`, which the approval gate turns
//! into a failed review (fail closed).

use crate::config::{binary_readable_paths, find_executable};
use crate::providers::ProviderAuth;
use crate::runtime::ApiHarnessDeps;
use bs_core::{
    package_review::{parse_review_answer, review_user_prompt},
    PackageReviewRequest, PackageReviewer, ReviewFuture, REVIEW_MODEL, REVIEW_SYSTEM_PROMPT,
};
use bs_harnesses::{CliHarnessKind, SecretScrubberAdapter};
use bs_proto::SessionId;
use bs_sandbox::{SandboxRunner, SandboxSpec, TextScrubber};
use bs_vault::{OutgoingHttpRequest, SecretScrubber, SecretSinkPolicy, VaultError};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;

/// The vault secret of the Anthropic API key (same name as the `api:anthropic/...` harness).
const ANTHROPIC_SECRET: &str = "anthropic";
const ANTHROPIC_BASE: &str = "https://api.anthropic.com";
const ANTHROPIC_HOST: &str = "api.anthropic.com";
const ANTHROPIC_VERSION: &str = "2023-06-01";
/// Room for a verdict with many findings.
const REVIEW_MAX_TOKENS: u32 = 8_000;
/// The longest one review may take.
const REVIEW_TIMEOUT: Duration = Duration::from_secs(600);

/// Reviews packages with [`REVIEW_MODEL`]; see the module docs.
pub struct LlmPackageReviewer {
    pub(crate) api: Option<ApiHarnessDeps>,
    pub(crate) providers: Option<Arc<ProviderAuth>>,
    pub(crate) sandbox: Result<Arc<dyn SandboxRunner>, String>,
    pub(crate) search_path: Vec<PathBuf>,
    pub(crate) user_home: Option<PathBuf>,
    pub(crate) tmp_root: PathBuf,
}

impl PackageReviewer for LlmPackageReviewer {
    fn review<'a>(&'a self, request: &'a PackageReviewRequest) -> ReviewFuture<'a> {
        Box::pin(async move {
            let prompt = review_user_prompt(request);
            let answer = match tokio::time::timeout(REVIEW_TIMEOUT, self.ask(&prompt)).await {
                Ok(answer) => answer?,
                Err(_) => {
                    return Err(format!(
                        "it ran longer than {} minutes",
                        REVIEW_TIMEOUT.as_secs() / 60
                    ))
                }
            };
            parse_review_answer(&answer, REVIEW_MODEL)
        })
    }
}

impl LlmPackageReviewer {
    /// The model's answer text: the API when an Anthropic key is stored, else the Claude CLI.
    async fn ask(&self, prompt: &str) -> Result<String, String> {
        if let Some(api) = &self.api {
            match self.ask_api(api, prompt).await {
                Err(ApiError::NoKey) => {}
                Err(ApiError::Failed(reason)) => return Err(reason),
                Ok(text) => return Ok(text),
            }
        }
        self.ask_cli(prompt).await
    }

    async fn ask_api(&self, api: &ApiHarnessDeps, prompt: &str) -> Result<String, ApiError> {
        // A session id of its own, so the lease cannot be used by any agent session.
        let session = SessionId::new_ulid();
        let leases = Arc::clone(&api.leases);
        let lease_session = session.clone();
        let placeholder = tokio::task::spawn_blocking(move || {
            leases
                .mint_lease(
                    &lease_session,
                    ANTHROPIC_SECRET,
                    SecretSinkPolicy {
                        allowed_domains: vec![ANTHROPIC_HOST.to_owned()],
                        ..SecretSinkPolicy::default()
                    },
                    REVIEW_TIMEOUT,
                )
                .map(|lease| lease.as_str().to_owned())
        })
        .await
        .map_err(|e| ApiError::Failed(format!("could not read the API key: {e}")))?
        .map_err(|e| match e {
            VaultError::SecretNotFound(_) => ApiError::NoKey,
            other => ApiError::Failed(format!("could not use the Anthropic API key: {other}")),
        })?;
        let request = build_review_request(ANTHROPIC_BASE, &placeholder, prompt);
        let response = api.http_client.send(&session, request).await;
        api.leases.revoke_session_leases(&session);
        let response = response
            .map_err(|e| ApiError::Failed(format!("the Anthropic API call failed: {e}")))?;
        if !response.status.is_success() {
            return Err(ApiError::Failed(format!(
                "the Anthropic API answered {}: {}",
                response.status,
                String::from_utf8_lossy(&response.body)
                    .chars()
                    .take(300)
                    .collect::<String>()
            )));
        }
        answer_text(&response.body).map_err(ApiError::Failed)
    }

    async fn ask_cli(&self, prompt: &str) -> Result<String, String> {
        let no_provider = "no Anthropic API key is stored and Claude is not signed in. Sign in \
                           to Claude or store an Anthropic API key in Settings → Providers";
        let providers = self.providers.as_ref().ok_or(no_provider)?;
        let sandbox = self
            .sandbox
            .as_ref()
            .map_err(|reason| format!("no kernel sandbox is available ({reason})"))?;
        let binary = find_executable("claude", &self.search_path)
            .ok_or("the `claude` CLI was not found and no Anthropic API key is stored")?;
        let providers = Arc::clone(providers);
        let credential =
            tokio::task::spawn_blocking(move || providers.cli_credential(CliHarnessKind::Claude))
                .await
                .map_err(|e| format!("could not read the Claude sign-in: {e}"))?
                .map_err(|_| no_provider.to_owned())?;

        let work = self
            .tmp_root
            .join(format!("package-review-{}", ulid::Ulid::new()));
        let config_dir = work.join("claude-config");
        std::fs::create_dir_all(&config_dir)
            .map_err(|e| format!("could not create the review folder: {e}"))?;
        let _cleanup = RemoveOnDrop(work.clone());

        let mut spec = SandboxSpec::new(work.clone());
        spec.allow_network = true;
        spec.writable_paths = vec![work.clone()];
        spec.readable_paths = binary_readable_paths(&binary, self.user_home.as_deref());
        spec.denied_paths = credential.denied.clone();
        spec.env_remove = credential.env_remove.clone();
        spec.env = credential.env.clone();
        // A fresh, empty config dir: the review reads no settings, hooks or memory of any
        // Claude login, and writes nothing outside its temp folder.
        let dir = |p: &PathBuf| p.to_string_lossy().into_owned();
        spec.env
            .insert("CLAUDE_CONFIG_DIR".to_owned(), dir(&config_dir));
        spec.env.insert("TMPDIR".to_owned(), dir(&work));
        spec.env.insert("CLAUDE_CODE_TMPDIR".to_owned(), dir(&work));
        spec.env.insert("HOME".to_owned(), dir(&work));
        let mut path = vec![binary.parent().map(PathBuf::from).unwrap_or_default()];
        path.extend(["/usr/bin", "/bin"].map(PathBuf::from));
        if let Ok(joined) = std::env::join_paths(&path) {
            spec.env
                .insert("PATH".to_owned(), joined.to_string_lossy().into_owned());
        }

        let scrubber: Arc<dyn TextScrubber> = Arc::new(SecretScrubberAdapter(Arc::new(
            SecretScrubber::from_secrets(credential.scrub.iter().map(|(n, v)| (n, v)))
                .map_err(|e| format!("could not prepare output scrubbing: {e}"))?,
        )));
        let args = cli_review_args();
        let mut child = sandbox
            .spawn(&spec, &binary, &args, scrubber)
            .await
            .map_err(|e| format!("the sandbox did not start the Claude CLI: {e}"))?;
        if let Some(mut stdin) = child.take_stdin() {
            let input = prompt.as_bytes().to_vec();
            tokio::spawn(async move {
                let _ = stdin.write_all(&input).await;
                let _ = stdin.shutdown().await;
            });
        }
        let output = child
            .wait_with_output()
            .await
            .map_err(|e| format!("the Claude CLI failed: {e}"))?;
        if output.exit_code != Some(0) {
            return Err(format!(
                "the Claude CLI ended with code {:?}: {}",
                output.exit_code,
                output.stderr.chars().take(300).collect::<String>()
            ));
        }
        cli_answer_text(&output.stdout)
    }
}

enum ApiError {
    /// No Anthropic API key is stored: try the CLI.
    NoKey,
    Failed(String),
}

struct RemoveOnDrop(PathBuf);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The one Messages API call of a review: the review model, the fixed system prompt, the
/// package as the user message, no tools, no streaming.
pub(crate) fn build_review_request(
    base_url: &str,
    api_key_placeholder: &str,
    prompt: &str,
) -> OutgoingHttpRequest {
    let body = serde_json::json!({
        "model": REVIEW_MODEL,
        "max_tokens": REVIEW_MAX_TOKENS,
        "system": REVIEW_SYSTEM_PROMPT,
        "messages": [{ "role": "user", "content": prompt }],
    });
    OutgoingHttpRequest::new(
        axum::http::Method::POST,
        format!("{}/v1/messages", base_url.trim_end_matches('/')),
    )
    .with_header("content-type", "application/json")
    .with_header("anthropic-version", ANTHROPIC_VERSION)
    .with_header("x-api-key", api_key_placeholder)
    .with_body(serde_json::to_vec(&body).unwrap_or_default())
}

/// The arguments of the review's `claude -p` run: the review model, the fixed system prompt,
/// no built-in tools, no MCP server, JSON output; the prompt comes on stdin.
pub(crate) fn cli_review_args() -> Vec<String> {
    [
        "-p",
        "--output-format",
        "json",
        "--model",
        REVIEW_MODEL,
        "--tools",
        "",
        "--strict-mcp-config",
        "--system-prompt",
        REVIEW_SYSTEM_PROMPT,
    ]
    .map(str::to_owned)
    .to_vec()
}

/// The text blocks of a Messages API answer.
fn answer_text(body: &[u8]) -> Result<String, String> {
    let value: serde_json::Value = serde_json::from_slice(body)
        .map_err(|e| format!("the Anthropic API answer could not be read: {e}"))?;
    let text: String = value["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|block| block["type"] == "text")
        .filter_map(|block| block["text"].as_str())
        .collect();
    if text.trim().is_empty() {
        return Err("the Anthropic API answer had no text".to_owned());
    }
    Ok(text)
}

/// The `result` text of `claude -p --output-format json`.
fn cli_answer_text(stdout: &str) -> Result<String, String> {
    let value: serde_json::Value = serde_json::from_str(stdout.trim())
        .map_err(|e| format!("the Claude CLI output could not be read: {e}"))?;
    if value["is_error"].as_bool() == Some(true) {
        return Err(format!(
            "the Claude CLI reported an error: {}",
            value["result"].as_str().unwrap_or("unknown")
        ));
    }
    value["result"]
        .as_str()
        .map(ToOwned::to_owned)
        .ok_or_else(|| "the Claude CLI output had no result".to_owned())
}

/// The reviewer of a runtime, for [`bs_core::ApprovalGate::set_reviewer`].
pub(crate) fn reviewer_for(shared: &crate::runtime::RuntimeShared) -> Arc<dyn PackageReviewer> {
    Arc::new(LlmPackageReviewer {
        api: shared.api.clone(),
        providers: shared.providers.clone(),
        sandbox: shared.sandbox.clone(),
        search_path: shared.config.search_path.clone(),
        user_home: shared.config.user_home.clone(),
        tmp_root: shared.config.session_tmp_root.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_api_request_uses_the_review_model_and_no_tools() {
        let req = build_review_request("https://api.anthropic.com/", "{{BS_SECRET:x}}", "files");
        assert_eq!(req.url, "https://api.anthropic.com/v1/messages");
        assert!(req
            .headers
            .iter()
            .any(|(k, v)| k == "x-api-key" && v == "{{BS_SECRET:x}}"));
        let body: serde_json::Value =
            serde_json::from_slice(req.body.as_deref().expect("body")).expect("json");
        assert_eq!(body["model"], REVIEW_MODEL);
        assert!(body.get("tools").is_none());
        assert!(body.get("stream").is_none());
        assert_eq!(body["system"], REVIEW_SYSTEM_PROMPT);
        assert_eq!(body["messages"][0]["content"], "files");
    }

    #[test]
    fn the_cli_runs_without_tools_or_mcp_servers() {
        let args = cli_review_args();
        let at = args.iter().position(|a| a == "--tools").expect("--tools");
        assert_eq!(args[at + 1], "");
        assert!(args.contains(&"--strict-mcp-config".to_owned()));
        assert!(!args.iter().any(|a| a == "--mcp-config"));
        assert!(args.contains(&REVIEW_MODEL.to_owned()));
    }

    #[test]
    fn answers_are_read_from_the_api_and_the_cli() {
        let api = br#"{"content":[{"type":"text","text":"{\"verdict\":\"pass\"}"}]}"#;
        assert_eq!(answer_text(api).expect("text"), "{\"verdict\":\"pass\"}");
        assert!(answer_text(br#"{"content":[]}"#).is_err());
        let cli = r#"{"type":"result","is_error":false,"result":"{}"}"#;
        assert_eq!(cli_answer_text(cli).expect("text"), "{}");
        assert!(cli_answer_text(r#"{"is_error":true,"result":"boom"}"#).is_err());
    }
}
