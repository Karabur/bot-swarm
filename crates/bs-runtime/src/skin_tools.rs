//! The Bot tools `skin.apply` and `skin.reload`.
//!
//! Skins and the Skin SDK are untrusted code (architecture §5.3), so every Bot may change them
//! with no approval and no self-update. Core reads the Bot's folder only inside the session's
//! own places (task worktree, project repository, Bot workspace, session temp folder), so the
//! tool cannot copy a file the Bot could not read itself.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use bs_mcp::{CallToolResult, McpSessionPrincipal, McpToolDefinition};
use bs_storage::AppPaths;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::mcp_backend::{fail, json_result, parse_args};
use crate::runtime::RuntimeShared;

/// Tool name: put a built skin, or a built Skin SDK, in place and reload the skin window.
pub const TOOL_SKIN_APPLY: &str = "skin.apply";

/// Tool name: reload the skin window.
pub const TOOL_SKIN_RELOAD: &str = "skin.reload";

#[derive(Debug, Deserialize)]
struct ApplyArgs {
    #[serde(default)]
    skin_path: Option<String>,
    #[serde(default)]
    sdk_path: Option<String>,
}

/// The tool definitions. Every session gets them.
pub(crate) fn tool_definitions() -> Vec<McpToolDefinition> {
    vec![
        McpToolDefinition {
            name: TOOL_SKIN_APPLY.to_owned(),
            description: "Put a changed skin, or a changed Skin SDK, into the running app at \
                          once. No approval, no app build and no restart: skins are untrusted \
                          code, so you may change them directly. `skin_path` is the folder of \
                          one built skin package (manifest.toml with kind = \"skin\", its \
                          entry file and its built JS). It replaces the skin with the same ID; \
                          the user can roll it back. `sdk_path` is a built Skin SDK folder \
                          (packages/skin-sdk/dist after `npm run build`); it replaces the SDK \
                          for every skin until the app is updated. Build first: Core copies \
                          the files as they are. The folders must be in your worktree, \
                          project, Bot workspace or session temp folder. A skin that asks for \
                          a new permission is refused; use app.request_change for that. In a \
                          checkout of Bot Swarm, also commit the change: the next app build \
                          ships it."
                .to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "skin_path": { "type": "string", "description": "Folder of one built skin package." },
                    "sdk_path": { "type": "string", "description": "Built Skin SDK folder (holds index.js and index.css)." }
                }
            }),
        },
        McpToolDefinition {
            name: TOOL_SKIN_RELOAD.to_owned(),
            description: "Load the skin window again, for example after skin.apply or to \
                          clear a broken state. Running sessions are not touched."
                .to_owned(),
            input_schema: json!({ "type": "object", "properties": {} }),
        },
    ]
}

/// `skin.apply`.
pub(crate) async fn apply(
    shared: &Arc<RuntimeShared>,
    principal: &McpSessionPrincipal,
    arguments: Value,
) -> Result<CallToolResult, CallToolResult> {
    let args: ApplyArgs = parse_args(arguments)?;
    let skin = args.skin_path.filter(|p| !p.trim().is_empty());
    let sdk = args.sdk_path.filter(|p| !p.trim().is_empty());
    if skin.is_none() && sdk.is_none() {
        return Err(fail("Give `skin_path`, `sdk_path`, or both."));
    }
    let gate = shared
        .approval_gate()
        .ok_or_else(|| fail("skins are not served on this node"))?;
    let roots = session_roots(shared, principal).await?;
    let actor = actor(principal);

    // The SDK first: the skin may need the new SDK.
    let mut out = json!({ "reloaded": true });
    if let Some(raw) = sdk {
        let source = contained_dir(&raw, &roots)?;
        let target = AppPaths::new(&shared.config.bot_swarm_home).skin_sdk_override_dir();
        let applied = gate
            .apply_skin_sdk_directly(&actor, &source, &target)
            .await
            .map_err(fail)?;
        out["sdk"] = json!({ "files": applied.files });
    }
    if let Some(raw) = skin {
        let source = contained_dir(&raw, &roots)?;
        let applied = gate
            .apply_skin_directly(&actor, &source)
            .await
            .map_err(fail)?;
        out["skin"] = json!({
            "package_id": applied.package_id,
            "files": applied.files,
            "snapshot_id": applied.snapshot_id,
            "note": "The skin window reloads when this skin is the active one.",
        });
    }
    json_result(&out)
}

/// `skin.reload`.
pub(crate) fn reload(shared: &Arc<RuntimeShared>) -> Result<CallToolResult, CallToolResult> {
    let gate = shared
        .approval_gate()
        .ok_or_else(|| fail("skins are not served on this node"))?;
    gate.reload_skin_window();
    json_result(&json!({ "reloaded": true }))
}

fn actor(principal: &McpSessionPrincipal) -> String {
    match &principal.bot_id {
        Some(bot) => format!("bot:{bot}"),
        None => format!("session:{}", principal.session_id),
    }
}

/// The folders where this session works: its task worktree, its project repository, its Bot
/// workspace and its temp folder.
async fn session_roots(
    shared: &RuntimeShared,
    principal: &McpSessionPrincipal,
) -> Result<Vec<PathBuf>, CallToolResult> {
    let mut roots = vec![shared
        .config
        .session_tmp_root
        .join(principal.session_id.as_str())];
    let session = shared
        .db
        .sessions()
        .get_session(&principal.session_id)
        .await
        .map_err(fail)?;
    if let Some(worktree) = session.as_ref().and_then(|s| s.worktree_path.as_ref()) {
        roots.push(PathBuf::from(worktree));
    }
    let project = principal
        .project_id
        .clone()
        .or_else(|| session.as_ref().and_then(|s| s.project_id.clone()));
    if let Some(project) = &project {
        if let Some(repo) = crate::executor::project_repo_root(shared, project).await {
            roots.push(repo);
        }
    }
    if let Some(bot_id) = &principal.bot_id {
        let bots = shared.db.bots();
        let mut bot = bots.get_bot(project.as_ref(), bot_id).await.map_err(fail)?;
        if bot.is_none() && project.is_some() {
            bot = bots.get_bot(None, bot_id).await.map_err(fail)?;
        }
        if let Some(bot) = bot {
            roots.push(PathBuf::from(bot.workspace_path));
        }
    }
    Ok(roots
        .into_iter()
        .filter_map(|root| root.canonicalize().ok())
        .collect())
}

/// Resolves `raw` (absolute, or relative to the first root that has it) and checks that it is a
/// folder inside one of `roots`, after symbolic links are resolved.
fn contained_dir(raw: &str, roots: &[PathBuf]) -> Result<PathBuf, CallToolResult> {
    let raw_path = Path::new(raw.trim());
    let candidates: Vec<PathBuf> = if raw_path.is_absolute() {
        vec![raw_path.to_path_buf()]
    } else {
        roots.iter().map(|root| root.join(raw_path)).collect()
    };
    for candidate in candidates {
        let Ok(resolved) = candidate.canonicalize() else {
            continue;
        };
        if roots.iter().any(|root| resolved.starts_with(root)) {
            if !resolved.is_dir() {
                return Err(fail(format!("`{raw}` is not a folder")));
            }
            return Ok(resolved);
        }
        return Err(fail(format!(
            "`{raw}` is outside your worktree, project, Bot workspace and session temp folder"
        )));
    }
    Err(fail(format!("`{raw}` was not found")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn contained_dir_accepts_folders_inside_the_roots_only() -> anyhow::Result<()> {
        let tmp = TempDir::new()?;
        std::fs::create_dir_all(tmp.path().join("work/skin"))?;
        let root = tmp.path().join("work").canonicalize()?;
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&outside)?;
        std::os::unix::fs::symlink(&outside, root.join("link"))?;
        let roots = vec![root.clone()];

        assert_eq!(contained_dir("skin", &roots).ok(), Some(root.join("skin")));
        assert!(contained_dir(&root.join("skin").to_string_lossy(), &roots).is_ok());
        assert!(contained_dir(&outside.to_string_lossy(), &roots).is_err());
        // A link inside the root that points out is resolved and refused.
        assert!(contained_dir("link", &roots).is_err());
        assert!(contained_dir("../outside", &roots).is_err());
        assert!(contained_dir("missing", &roots).is_err());
        Ok(())
    }
}
