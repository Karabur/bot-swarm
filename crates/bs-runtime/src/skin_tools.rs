//! The Bot tools `skin.apply` and `skin.reload`.
//!
//! Skins and the Skin SDK are untrusted code (architecture §5.3), so every Bot may change them
//! with no approval and no self-update. Core reads the Bot's folder only inside the session's
//! own places (task worktree, project repository, Bot workspace, session temp folder), so the
//! tool cannot copy a file the Bot could not read itself.
//!
//! A change built in a task worktree of the project repository also lands there: before it
//! applies anything, `skin.apply` checks that the task branch is committed, changes skin files
//! only, and is a fast-forward of the branch checked out in the user's checkout. After the
//! apply, Core fast-forwards that branch. So a skin change is live and on `main` in one step,
//! and the user merges nothing.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use bs_mcp::{CallToolResult, McpSessionPrincipal, McpToolDefinition};
use bs_storage::AppPaths;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::mcp_backend::{fail, json_result, parse_args};
use crate::runtime::RuntimeShared;
use crate::self_update::classify::is_skin_only;
use crate::self_update::pipeline::git;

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
                          a new permission is refused; use app.request_change for that. When \
                          you build in a task worktree of the project repository, commit \
                          first: Core then also fast-forwards the user's checked-out branch \
                          (usually main) to your commit, so the next app build ships it and \
                          nobody merges by hand. It refuses, and applies nothing, when the \
                          worktree has uncommitted changes, when your branch changes files \
                          outside the skins, or when the user's branch has moved on (then \
                          rebase onto it, build again and call again)."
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
    let places = session_places(shared, principal).await?;
    let roots = &places.roots;
    let actor = actor(principal);
    let sdk_source = sdk.map(|raw| contained_dir(&raw, roots)).transpose()?;
    let skin_source = skin.map(|raw| contained_dir(&raw, roots)).transpose()?;

    // Checked before anything changes, so a refused landing applies nothing.
    let landing = match (&places.worktree, &places.repo) {
        (Some(worktree), Some(repo))
            if worktree != repo
                && sdk_source
                    .iter()
                    .chain(skin_source.iter())
                    .any(|source| source.starts_with(worktree)) =>
        {
            plan_landing(worktree, repo).await.map_err(fail)?
        }
        _ => None,
    };

    // The SDK first: the skin may need the new SDK.
    let mut out = json!({ "reloaded": true });
    if let Some(source) = sdk_source {
        let target = AppPaths::new(&shared.config.bot_swarm_home).skin_sdk_override_dir();
        let applied = gate
            .apply_skin_sdk_directly(&actor, &source, &target)
            .await
            .map_err(fail)?;
        out["sdk"] = json!({ "files": applied.files });
    }
    if let Some(source) = skin_source {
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
    if let Some(landing) = landing {
        out["landed"] = match land(&landing).await {
            Ok(()) => json!({
                "branch": landing.branch,
                "commit": landing.commit,
                "note": format!(
                    "`{}` of the user's checkout now has your commits. The next app build ships them.",
                    landing.branch
                ),
            }),
            Err(reason) => json!({
                "branch": landing.branch,
                "error": format!(
                    "The change is live, but Core could not fast-forward `{}` ({reason}). Tell \
                     the user.",
                    landing.branch
                ),
            }),
        };
    }
    json_result(&out)
}

/// A task branch that `skin.apply` fast-forwards the user's checkout to.
#[derive(Debug, PartialEq, Eq)]
struct Landing {
    /// The user's checkout.
    repo: PathBuf,
    /// The branch checked out there.
    branch: String,
    /// The HEAD of the task worktree.
    commit: String,
}

/// Checks that the task branch in `worktree` can land on the checkout `repo`. `None` when the
/// checkout already has it. The error tells the Bot what to do.
async fn plan_landing(worktree: &Path, repo: &Path) -> Result<Option<Landing>, String> {
    let dirty = git(worktree, &["status", "--porcelain"]).await?;
    if !dirty.is_empty() {
        return Err(format!(
            "Your worktree has changes that are not committed:\n{dirty}\nCommit them on your \
             task branch, then call skin.apply again. Core puts the change live and on the \
             user's branch in one step."
        ));
    }
    let commit = git(worktree, &["rev-parse", "--verify", "HEAD^{commit}"]).await?;
    let head = git(repo, &["rev-parse", "--verify", "HEAD^{commit}"]).await?;
    let branch = git(repo, &["rev-parse", "--abbrev-ref", "HEAD"]).await?;
    if is_ancestor(repo, &commit, &head).await {
        return Ok(None);
    }
    if !is_ancestor(repo, &head, &commit).await {
        return Err(format!(
            "`{branch}` of the user's checkout has commits that your branch does not have. In \
             your worktree run `git rebase {branch}`, build again, and call skin.apply again."
        ));
    }
    let changed = git(
        repo,
        &["diff", "--name-only", "--no-renames", &head, &commit],
    )
    .await?;
    let paths: Vec<&str> = changed.lines().filter(|line| !line.is_empty()).collect();
    if paths.is_empty() {
        return Ok(None);
    }
    if !is_skin_only(&paths) {
        let other: Vec<&str> = paths
            .iter()
            .copied()
            .filter(|path| !is_skin_only(&[path]))
            .collect();
        return Err(format!(
            "Your branch also changes files outside the skins ({}). skin.apply lands skin \
             commits only. Put the skin change on a branch of its own, or ship the whole \
             change with self_update.request.",
            other.join(", ")
        ));
    }
    Ok(Some(Landing {
        repo: repo.to_path_buf(),
        branch,
        commit,
    }))
}

/// Fast-forwards the user's checkout to the task branch.
async fn land(landing: &Landing) -> Result<(), String> {
    git(
        &landing.repo,
        &["merge", "--ff-only", "--quiet", &landing.commit],
    )
    .await
    .map(|_| ())
    .map_err(|err| err.lines().next().unwrap_or("git refused").to_owned())
}

async fn is_ancestor(repo: &Path, ancestor: &str, of: &str) -> bool {
    git(repo, &["merge-base", "--is-ancestor", ancestor, of])
        .await
        .is_ok()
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

/// The folders where a session works. All paths are canonical.
struct SessionPlaces {
    /// Its task worktree, project repository, Bot workspace and temp folder.
    roots: Vec<PathBuf>,
    /// Its task worktree.
    worktree: Option<PathBuf>,
    /// The repository of its Project: the user's checkout.
    repo: Option<PathBuf>,
}

async fn session_places(
    shared: &RuntimeShared,
    principal: &McpSessionPrincipal,
) -> Result<SessionPlaces, CallToolResult> {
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
    let worktree = session
        .as_ref()
        .and_then(|s| s.worktree_path.as_ref())
        .and_then(|path| PathBuf::from(path).canonicalize().ok());
    roots.extend(worktree.clone());
    let project = principal
        .project_id
        .clone()
        .or_else(|| session.as_ref().and_then(|s| s.project_id.clone()));
    let repo = match &project {
        Some(project) => crate::executor::project_repo_root(shared, project)
            .await
            .and_then(|repo| repo.canonicalize().ok()),
        None => None,
    };
    roots.extend(repo.clone());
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
    Ok(SessionPlaces {
        roots: roots
            .into_iter()
            .filter_map(|root| root.canonicalize().ok())
            .collect(),
        worktree,
        repo,
    })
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

    fn sh_git(dir: &Path, args: &[&str]) -> anyhow::Result<()> {
        let status = std::process::Command::new("git")
            .current_dir(dir)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .status()?;
        anyhow::ensure!(status.success(), "git {args:?} failed");
        Ok(())
    }

    fn write(path: &Path, text: &str) -> anyhow::Result<()> {
        std::fs::create_dir_all(path.parent().unwrap_or(path))?;
        std::fs::write(path, text)?;
        Ok(())
    }

    /// The user's checkout on `main` and a task worktree on branch `task`.
    fn checkout_and_worktree(tmp: &TempDir) -> anyhow::Result<(PathBuf, PathBuf)> {
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo)?;
        sh_git(&repo, &["init", "--quiet", "--initial-branch=main"])?;
        write(&repo.join("packages/skin-sdk/src/theme.css"), "a\n")?;
        write(&repo.join("crates/core.rs"), "a\n")?;
        sh_git(&repo, &["add", "-A"])?;
        sh_git(&repo, &["commit", "--quiet", "-m", "base"])?;
        let wt = tmp.path().join("wt");
        sh_git(
            &repo,
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                "task",
                wt.to_str().unwrap_or("wt"),
            ],
        )?;
        Ok((repo.canonicalize()?, wt.canonicalize()?))
    }

    #[tokio::test]
    async fn a_committed_skin_branch_lands_on_the_checkout() -> anyhow::Result<()> {
        let tmp = TempDir::new()?;
        let (repo, wt) = checkout_and_worktree(&tmp)?;

        // Nothing committed yet: nothing to land.
        assert_eq!(
            plan_landing(&wt, &repo).await.map_err(anyhow::Error::msg)?,
            None
        );

        write(&wt.join("packages/skin-sdk/src/theme.css"), "b\n")?;
        let dirty = plan_landing(&wt, &repo).await;
        assert!(dirty.is_err_and(|e| e.contains("not committed")));

        sh_git(&wt, &["commit", "--quiet", "-am", "skin"])?;
        let landing = plan_landing(&wt, &repo)
            .await
            .map_err(anyhow::Error::msg)?
            .ok_or_else(|| anyhow::anyhow!("expected a landing"))?;
        assert_eq!(landing.branch, "main");
        land(&landing).await.map_err(anyhow::Error::msg)?;
        assert_eq!(
            std::fs::read_to_string(repo.join("packages/skin-sdk/src/theme.css"))?,
            "b\n"
        );
        // Landed: a second apply has nothing to land.
        assert_eq!(
            plan_landing(&wt, &repo).await.map_err(anyhow::Error::msg)?,
            None
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_branch_with_core_code_or_behind_main_is_refused() -> anyhow::Result<()> {
        let tmp = TempDir::new()?;
        let (repo, wt) = checkout_and_worktree(&tmp)?;

        write(&wt.join("crates/core.rs"), "b\n")?;
        sh_git(&wt, &["commit", "--quiet", "-am", "core"])?;
        let core = plan_landing(&wt, &repo).await;
        assert!(core.is_err_and(|e| e.contains("crates/core.rs")));

        sh_git(&wt, &["reset", "--quiet", "--hard", "main"])?;
        write(&wt.join("packages/skin-sdk/src/theme.css"), "b\n")?;
        sh_git(&wt, &["commit", "--quiet", "-am", "skin"])?;
        write(&repo.join("crates/core.rs"), "c\n")?;
        sh_git(&repo, &["commit", "--quiet", "-am", "main moved"])?;
        let behind = plan_landing(&wt, &repo).await;
        assert!(behind.is_err_and(|e| e.contains("git rebase main")));
        Ok(())
    }
}
