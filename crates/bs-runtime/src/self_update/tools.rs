//! The two Core MCP tools of self-update: `self_update.request` and `self_update.status`.
//!
//! They are listed and callable only for a session where the `bundled.sandbox.self-dev`
//! extension is active. The tools carry no authority of their own: a request only starts a
//! sandboxed build and puts a decision in front of the user.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use bs_mcp::{CallToolResult, McpSessionPrincipal, McpToolDefinition};
use serde::Deserialize;
use serde_json::{json, Value};

use super::{RequestInput, UpdateStatus, TOOL_SELF_UPDATE_REQUEST, TOOL_SELF_UPDATE_STATUS};
use crate::mcp_backend::{fail, json_result, parse_args};
use crate::runtime::RuntimeShared;

/// Longest wait of one `self_update.status` call. It stays below the tool-call time limit of
/// the agent CLIs.
const MAX_WAIT_SECONDS: u64 = 50;

#[derive(Debug, Deserialize)]
struct RequestArgs {
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    retry_request_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct StatusArgs {
    #[serde(default)]
    request_id: Option<String>,
    #[serde(default)]
    wait_seconds: Option<u64>,
}

/// The tool definitions, for a session that may use them.
pub(crate) fn tool_definitions() -> Vec<McpToolDefinition> {
    vec![
        McpToolDefinition {
            name: TOOL_SELF_UPDATE_REQUEST.to_owned(),
            description: "Ask Bot Swarm to build and install your change to Bot Swarm itself. \
                          Call it from a task session with an isolated worktree, after you \
                          committed the change on the task branch. Core takes the commit from \
                          the HEAD of your worktree (uncommitted changes are refused), builds \
                          it in its own sandbox, and then asks the user to approve the diff \
                          against the running build. The call returns at once with a \
                          `request_id`; follow the build with `self_update.status`. You cannot \
                          install or restart anything yourself, and you cannot approve. \
                          With `retry_request_id`, Core builds the same commit of an earlier \
                          request again; use this after a build failed for a reason outside \
                          the commit. A retry needs no worktree, so the chat that started the \
                          task can call it after the task ended."
                .to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "summary": {
                        "type": "string",
                        "description": "What the change does and why, in a few sentences. The user reads this next to the diff. Required, except with retry_request_id (the earlier summary is used)."
                    },
                    "retry_request_id": {
                        "type": "string",
                        "description": "The earlier request (build_failed, failed or superseded) of this session or of a task it started. Core builds its commit again."
                    }
                }
            }),
        },
        McpToolDefinition {
            name: TOOL_SELF_UPDATE_STATUS.to_owned(),
            description: "Read the state of a self-update request: `building`, `build_failed` \
                          (with the end of the build log), `pending_approval`, `rejected`, \
                          `installing`, `installed`, `active`, `failed`, `rolled_back` or \
                          `superseded`. With `wait_seconds` the call waits for the build to \
                          end. Without `request_id` it reads the newest request of this \
                          session or of a task that it started."
                .to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "request_id": { "type": "string" },
                    "wait_seconds": { "type": "integer", "minimum": 0, "maximum": MAX_WAIT_SECONDS, "default": 0 }
                }
            }),
        },
    ]
}

fn ensure_enabled(
    shared: &RuntimeShared,
    principal: &McpSessionPrincipal,
) -> Result<(), CallToolResult> {
    if shared.self_update.session_enabled(&principal.session_id) {
        Ok(())
    } else {
        Err(fail(
            "Self-update is not enabled for this session. The user switches on the \
             `bundled.sandbox.self-dev` extension for a Bot, and it applies only in a checkout \
             of Bot Swarm.",
        ))
    }
}

/// `self_update.request`.
pub(crate) async fn request(
    shared: &Arc<RuntimeShared>,
    principal: &McpSessionPrincipal,
    arguments: Value,
) -> Result<CallToolResult, CallToolResult> {
    ensure_enabled(shared, principal)?;
    let args: RequestArgs = parse_args(arguments)?;
    let summary = args.summary.filter(|summary| !summary.trim().is_empty());
    if let Some(earlier) = args.retry_request_id.as_deref() {
        let request = shared
            .self_update
            .retry(earlier.trim(), &principal.session_id, summary)
            .await
            .map_err(fail)?;
        return json_result(&shared.self_update.bot_view(&request));
    }
    let Some(summary) = summary else {
        return Err(fail("Give a short `summary` of what the change does."));
    };
    let session = shared
        .db
        .sessions()
        .get_session(&principal.session_id)
        .await
        .map_err(fail)?
        .ok_or_else(|| fail("this session has no record"))?;
    // Core made the worktree from the project's repository; the Bot cannot name another one.
    let Some(worktree) = session.worktree_path.as_ref().map(PathBuf::from) else {
        return Err(fail(
            "A self-update is built from the commit of a task worktree, and this session has \
             none. Start a task with `session.spawn_task` and `isolate_worktree: true`, make \
             and commit the change there, and call `self_update.request` from that task. To \
             build the commit of an earlier request again, pass `retry_request_id`.",
        ));
    };
    let Some(project_id) = principal
        .project_id
        .clone()
        .or_else(|| session.project_id.clone())
    else {
        return Err(fail("this session belongs to no Project"));
    };
    let Some(repo_root) = crate::executor::project_repo_root(shared, &project_id).await else {
        return Err(fail("the Project of this session has no repository"));
    };
    let input = RequestInput {
        session_id: principal.session_id.clone(),
        origin_session_id: session.origin_session_id.clone(),
        bot_id: principal.bot_id.as_ref().map(|id| id.as_str().to_owned()),
        project_id: Some(project_id.as_str().to_owned()),
        repo_root,
        worktree,
        branch: session.worktree_branch.clone(),
        summary,
    };
    let request = shared.self_update.request(input).await.map_err(fail)?;
    json_result(&shared.self_update.bot_view(&request))
}

/// `self_update.status`.
pub(crate) async fn status(
    shared: &Arc<RuntimeShared>,
    principal: &McpSessionPrincipal,
    arguments: Value,
) -> Result<CallToolResult, CallToolResult> {
    ensure_enabled(shared, principal)?;
    let args: StatusArgs = parse_args(arguments)?;
    let service = &shared.self_update;
    let found = match &args.request_id {
        // A session reads its own requests and those of the tasks it started.
        Some(id) => service
            .get(id)
            .filter(|request| request.belongs_to(&principal.session_id)),
        None => service.latest_for_session(&principal.session_id),
    };
    let Some(mut request) = found else {
        return Err(fail("no self-update request of this session was found"));
    };
    let wait = args.wait_seconds.unwrap_or(0).min(MAX_WAIT_SECONDS);
    if wait > 0 && request.status == UpdateStatus::Building {
        if let Some(later) = service
            .wait_while(
                &request.id,
                UpdateStatus::Building,
                Duration::from_secs(wait),
            )
            .await
        {
            request = later;
        }
    }
    json_result(&service.bot_view(&request))
}
