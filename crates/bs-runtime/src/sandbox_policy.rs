//! The effective sandbox policy for CLI turns: core deny list + user deny list + CLI run mode.
//!
//! Permission model (`SEC-U2`): the OS kernel sandbox (`nono` / Seatbelt / Landlock) is the
//! guard. CLI agents run in full-access mode inside it by default, and the deny list keeps
//! personal data and Bot Swarm's own state out of reach even when it sits inside a granted path.
//!
//! - **Core entries** are compiled in, always enforced, and read-only in Settings.
//! - **User entries** live in `state.db` (`bs_storage::SandboxPolicyRepo`), are read again for
//!   every CLI turn (no restart needed), and can be changed only from the trusted Settings
//!   window or `bot-swarm-daemon sandbox`. Every change writes an `audit_logs` row.

use crate::config::{carve_deny, dedup_paths, RuntimeConfig};
use crate::runtime::RuntimeShared;
use bs_harnesses::TurnRequest;
use bs_proto::{BotManifest, CliMode};
use bs_sandbox::{canonicalize_best_effort, SandboxSpec};
use bs_storage::{AppPaths, DenyUpsert, NewAuditLog, SandboxDenyRecord, StorageDb, StorageError};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Audit `action_kind` for adding a user deny entry.
pub const AUDIT_DENY_ADD: &str = "sandbox.deny_add";
/// Audit `action_kind` for changing the note of a user deny entry.
pub const AUDIT_DENY_NOTE: &str = "sandbox.deny_note";
/// Audit `action_kind` for removing a user deny entry.
pub const AUDIT_DENY_REMOVE: &str = "sandbox.deny_remove";
/// Audit `action_kind` for changing the node-wide default CLI mode.
pub const AUDIT_CLI_MODE_SET: &str = "sandbox.cli_mode_set";

/// Sandbox backends that are real OS kernel sandboxes (CLI full access is allowed only there).
const KERNEL_SANDBOX_BACKENDS: &[&str] = &["nono", "macos_seatbelt", "linux_landlock"];

/// Home directories the policy is evaluated against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxPolicyPaths {
    /// The OS user's home (`$HOME`); `~/` entries expand against it.
    pub user_home: Option<PathBuf>,
    /// Bot Swarm home (`~/.bot-swarm`).
    pub bot_swarm_home: PathBuf,
}

impl SandboxPolicyPaths {
    /// Paths of a running agent runtime.
    pub fn from_config(config: &RuntimeConfig) -> Self {
        Self {
            user_home: config.user_home.clone(),
            bot_swarm_home: config.bot_swarm_home.clone(),
        }
    }

    /// `$HOME` plus the Bot Swarm home of `paths` (for Settings UIs and the admin CLI).
    pub fn for_app_paths(paths: &AppPaths) -> Self {
        Self {
            user_home: bs_storage::os_user_home(),
            bot_swarm_home: paths.home_dir().to_path_buf(),
        }
    }

    /// Directory that holds per-run `nono` profiles (denied inside every sandbox).
    pub fn nono_profile_dir(&self) -> PathBuf {
        nono_profile_dir(&self.bot_swarm_home)
    }

    fn home_or_placeholder(&self) -> PathBuf {
        self.user_home
            .clone()
            .unwrap_or_else(|| PathBuf::from("/nonexistent-home"))
    }
}

/// Per-run `nono` profiles live under the Bot Swarm home, which no agent can write.
pub fn nono_profile_dir(bot_swarm_home: &Path) -> PathBuf {
    bot_swarm_home.join("sandbox").join("nono-profiles")
}

/// A built-in deny entry (always enforced, read-only in Settings).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoreDenyEntry {
    /// Absolute path.
    pub path: String,
    /// Why it is denied.
    pub reason: String,
    /// `true` for `~/.bot-swarm/bots`: denied for every Bot except the one that owns the
    /// workspace inside it.
    pub per_bot: bool,
    /// `true` for `~/.bot-swarm/projects`: denied except, for a session in a Project, that
    /// Project's `context/` (read-write), `workflows/` and `project.toml` (read-only).
    #[serde(default)]
    pub per_project: bool,
}

/// The built-in deny list, with a reason for each entry.
///
/// Matches what [`crate::config`] puts into every CLI turn: [`SandboxSpec::default_denied_paths`],
/// the `state.db` WAL files, `node.json`, the admin socket, one denial per sibling Bot
/// workspace, and the rest of the Bot Swarm home except the session's own paths (its Bot
/// workspace, sockets, and the `context/` and `workflows/` folders of its Project). The per-run
/// nono profile directory is added by the sandbox runner itself.
///
/// The Bot Swarm home itself comes last, so a path under a more specific entry shows that
/// entry's reason.
pub fn core_deny_entries(paths: &SandboxPolicyPaths) -> Vec<CoreDenyEntry> {
    let home = paths.home_or_placeholder();
    let bs = &paths.bot_swarm_home;
    let reason_for = |p: &Path| -> &'static str {
        let rel_home = p.strip_prefix(&home).ok();
        let rel_bs = p.strip_prefix(bs).ok();
        match (
            rel_home.and_then(Path::to_str),
            rel_bs.and_then(Path::to_str),
        ) {
            (_, Some("packages")) => {
                "Installed extensions: only Core may change them (SEC-U1 self-update approval)"
            }
            (_, Some("vault")) => "Bot Swarm secret vault",
            (_, Some("state.db" | "state.db-wal" | "state.db-shm")) => {
                "Bot Swarm database: config trust pins, audit log, and this deny list"
            }
            (_, Some("node.json")) => "This node's identity key",
            (_, Some("run/admin.sock")) => "Admin socket of this node",
            (_, Some("bots")) => "Other Bots' workspaces (each Bot can reach only its own)",
            (_, Some("browsers")) => {
                "Sandboxed browser profiles and runtimes (managed by Core)"
            }
            (Some(".ssh"), _) => "SSH private keys",
            (Some(".aws"), _) => "AWS credentials",
            (Some(".gnupg"), _) => "GPG private keys",
            (Some(".config/gh"), _) => "GitHub CLI token",
            _ => "Built-in protection",
        }
    };

    let mut paths_out: Vec<PathBuf> = SandboxSpec::default_denied_paths(&home, bs);
    paths_out.push(bs.join("state.db-wal"));
    paths_out.push(bs.join("state.db-shm"));
    paths_out.push(bs.join("node.json"));
    paths_out.push(bs.join("run").join("admin.sock"));
    let bots_dir = bs.join("bots");
    let mut out: Vec<CoreDenyEntry> = dedup_paths(paths_out)
        .into_iter()
        .map(|p| CoreDenyEntry {
            reason: reason_for(&p).to_owned(),
            per_bot: p == bots_dir,
            per_project: false,
            path: p.to_string_lossy().into_owned(),
        })
        .collect();
    out.push(CoreDenyEntry {
        path: paths.nono_profile_dir().to_string_lossy().into_owned(),
        reason: "Per-run sandbox profiles written by Bot Swarm".to_owned(),
        per_bot: false,
        per_project: false,
    });
    out.push(CoreDenyEntry {
        path: bs.join("projects").to_string_lossy().into_owned(),
        reason: "Project folders: a session in a Project can read and write that Project's \
                 context folder and read its workflows and project.toml. Other Projects, task \
                 worktrees and context caches stay denied"
            .to_owned(),
        per_bot: false,
        per_project: true,
    });
    out.push(CoreDenyEntry {
        path: bs.to_string_lossy().into_owned(),
        reason: "Bot Swarm's own state: other sessions' gateways and SSH agents, provider \
                 logins, logs. A session reaches only its own Bot workspace and sockets here, \
                 plus the context and workflows folders of the Project it runs in"
            .to_owned(),
        per_bot: false,
        per_project: false,
    });
    out
}

/// Expands a stored deny path (`/abs` or `~/rel`) against `user_home`.
///
/// Returns `None` for `~/` entries when the home directory is unknown.
pub fn expand_deny_path(raw: &str, user_home: Option<&Path>) -> Option<PathBuf> {
    if let Some(rest) = raw.strip_prefix("~/") {
        return user_home.map(|h| h.join(rest));
    }
    raw.starts_with('/').then(|| PathBuf::from(raw))
}

/// A user deny entry as shown in Settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserDenyView {
    /// Stored form (`~/...` or absolute).
    pub path: String,
    /// Absolute path the entry expands to on this node (`None` if `$HOME` is unknown).
    pub expanded: Option<String>,
    /// Whether the expanded path currently exists.
    pub exists: bool,
    pub note: String,
    /// `seed` (shipped default) or `user`.
    pub origin: String,
    pub updated_at_ms: i64,
}

impl UserDenyView {
    fn from_record(rec: SandboxDenyRecord, user_home: Option<&Path>) -> Self {
        let expanded = expand_deny_path(&rec.path, user_home);
        Self {
            exists: expanded.as_ref().is_some_and(|p| p.exists()),
            expanded: expanded.map(|p| p.to_string_lossy().into_owned()),
            path: rec.path,
            note: rec.note,
            origin: rec.origin,
            updated_at_ms: rec.updated_at_ms,
        }
    }
}

/// Everything the Settings → Sandbox section renders.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxPolicyView {
    pub core: Vec<CoreDenyEntry>,
    pub user: Vec<UserDenyView>,
    /// Node-wide default CLI mode (`full_access` / `cli_default`); bot.toml `cli_mode` overrides.
    pub cli_mode_default: CliMode,
}

/// Loads the Settings view of the policy (seeds the user list on first use).
pub async fn load_policy_view(
    db: &StorageDb,
    paths: &SandboxPolicyPaths,
) -> Result<SandboxPolicyView, StorageError> {
    let repo = db.sandbox_policy();
    let user_home = paths.user_home.as_deref();
    let user = repo
        .list_denies()
        .await?
        .into_iter()
        .map(|r| UserDenyView::from_record(r, user_home))
        .collect();
    Ok(SandboxPolicyView {
        core: core_deny_entries(paths),
        user,
        cli_mode_default: repo.cli_mode_default().await?,
    })
}

/// Which list denied a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DenySource {
    Core,
    User,
}

/// Answer of "Test a path": is it readable by bots under the effective policy?
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathCheck {
    /// The path as typed.
    pub input: String,
    /// Absolute, canonicalized path that was checked.
    pub resolved: String,
    /// `true` when a deny entry covers the path, so no Bot can read or write it.
    pub denied: bool,
    pub source: Option<DenySource>,
    /// The deny entry that matched (stored form for user entries).
    pub matched_entry: Option<String>,
    /// Reason (core) or note (user) of the matched entry.
    pub reason: Option<String>,
    /// One-paragraph plain-language answer.
    pub explanation: String,
}

/// One deny entry, canonicalized for matching.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DenyRule {
    /// Canonical absolute path the entry denies.
    pub path: PathBuf,
    /// The entry as listed: the absolute path of a core entry, the stored form of a user entry.
    pub entry: String,
    pub source: DenySource,
    /// Reason (core) or note (user).
    pub reason: String,
    /// `true` for `~/.bot-swarm/bots` (see [`CoreDenyEntry::per_bot`]).
    pub per_bot: bool,
    /// `true` for `~/.bot-swarm/projects` (see [`CoreDenyEntry::per_project`]).
    pub per_project: bool,
}

impl DenyRule {
    /// The plain-language answer for a path this rule denies.
    pub fn explanation(&self) -> String {
        match self.source {
            DenySource::Core if self.per_bot => "Denied for every Bot except the Bot that owns \
                                                 this workspace (built-in, cannot be removed)."
                .to_owned(),
            DenySource::Core if self.per_project => "Denied, except for sessions in this \
                 Project: they can read and write its `context` folder and read its `workflows` \
                 folder and `project.toml` (built-in, cannot be removed)."
                .to_owned(),
            DenySource::Core => {
                "Denied: no Bot can read or write this path (built-in, cannot be removed)."
                    .to_owned()
            }
            DenySource::User => format!(
                "Denied by your deny list entry `{}`: no Bot can read or write this path, even \
                 inside a granted folder. Exception: a session whose own workspace or project \
                 is inside this entry still reaches that workspace.",
                self.entry
            ),
        }
    }
}

/// The effective deny list (core entries first, then user entries), as [`check_path`] and the
/// Settings tree evaluate it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DenyRules {
    rules: Vec<DenyRule>,
}

impl DenyRules {
    /// Builds the rules from the core list and the stored user entries.
    pub fn new(paths: &SandboxPolicyPaths, user: &[SandboxDenyRecord]) -> Self {
        let user_home = paths.user_home.as_deref();
        let core = core_deny_entries(paths).into_iter().map(|e| DenyRule {
            path: canonicalize_best_effort(Path::new(&e.path)),
            entry: e.path,
            source: DenySource::Core,
            reason: e.reason,
            per_bot: e.per_bot,
            per_project: e.per_project,
        });
        let user = user.iter().filter_map(|r| {
            expand_deny_path(&r.path, user_home).map(|p| DenyRule {
                path: canonicalize_best_effort(&p),
                entry: r.path.clone(),
                source: DenySource::User,
                reason: r.note.clone(),
                per_bot: false,
                per_project: false,
            })
        });
        Self {
            rules: core.chain(user).collect(),
        }
    }

    /// Reads the user entries from `db` and builds the rules.
    pub async fn load(db: &StorageDb, paths: &SandboxPolicyPaths) -> Result<Self, StorageError> {
        let user = db.sandbox_policy().list_denies().await?;
        Ok(Self::new(paths, &user))
    }

    /// Every rule, core entries first.
    pub fn rules(&self) -> &[DenyRule] {
        &self.rules
    }

    /// The rule that denies the canonical path `resolved`, if any. A core entry wins over a user
    /// entry; within a list the first entry wins.
    pub fn covering(&self, resolved: &Path) -> Option<&DenyRule> {
        self.rules.iter().find(|r| resolved.starts_with(&r.path))
    }

    /// The rules strictly inside the canonical path `resolved`.
    pub fn inside<'a>(&'a self, resolved: &'a Path) -> impl Iterator<Item = &'a DenyRule> + 'a {
        self.rules
            .iter()
            .filter(move |r| r.path != resolved && r.path.starts_with(resolved))
    }
}

/// Expands `raw` (absolute, `~` or `~/...`) for a Settings check.
pub fn expand_settings_path(
    raw: &str,
    paths: &SandboxPolicyPaths,
) -> Result<PathBuf, StorageError> {
    let trimmed = raw.trim();
    if trimmed == "~" {
        paths.user_home.clone()
    } else {
        expand_deny_path(trimmed, paths.user_home.as_deref())
    }
    .ok_or_else(|| {
        StorageError::InvalidArgument(format!(
            "`{trimmed}` must be an absolute path or start with `~/`"
        ))
    })
}

/// Checks `raw` (absolute or `~/`) against the core and user deny lists.
pub async fn check_path(
    db: &StorageDb,
    paths: &SandboxPolicyPaths,
    raw: &str,
) -> Result<PathCheck, StorageError> {
    let trimmed = raw.trim();
    let resolved = canonicalize_best_effort(&expand_settings_path(trimmed, paths)?);
    let rules = DenyRules::load(db, paths).await?;
    let resolved_text = resolved.to_string_lossy().into_owned();
    let check = match rules.covering(&resolved) {
        Some(rule) => PathCheck {
            input: trimmed.to_owned(),
            resolved: resolved_text,
            denied: true,
            source: Some(rule.source),
            explanation: rule.explanation(),
            matched_entry: Some(rule.entry.clone()),
            reason: Some(rule.reason.clone()),
        },
        None => PathCheck {
            input: trimmed.to_owned(),
            resolved: resolved_text,
            denied: false,
            source: None,
            matched_entry: None,
            reason: None,
            explanation: NOT_DENIED_EXPLANATION.to_owned(),
        },
    };
    Ok(check)
}

/// The plain-language answer for a path that no deny entry covers.
pub const NOT_DENIED_EXPLANATION: &str = "Not on the deny list. A Bot can read this path only \
     when the sandbox grants it for that run: the Bot's own workspace, the project repository or \
     task worktree, and the CLI's install and state folders. nono also keeps its own built-in \
     denials (credentials, keychains, browser data, shell history).";

/// Whether `backend` (a [`bs_sandbox::SandboxRunner::name`]) is an OS kernel sandbox.
pub fn is_kernel_sandbox_backend(backend: &str) -> bool {
    KERNEL_SANDBOX_BACKENDS.contains(&backend)
}

/// The CLI mode for a Bot: its bot.toml `cli_mode`, else the node default.
pub fn effective_cli_mode(bot: Option<&BotManifest>, node_default: CliMode) -> CliMode {
    bot.and_then(|m| m.cli_mode).unwrap_or(node_default)
}

/// The user deny entries (canonical) for one turn: `(paths to deny, deny roots)`.
///
/// An entry that contains a path in `keep` (the session's workspace root, the Bot's own
/// workspace) stays on the list, but only around those paths: everything else in it is denied
/// child by child ([`carve_deny`]), and the whole entry becomes a deny root, so the security
/// kernel refuses every grant inside or around it. So a project inside a denied folder such as
/// `~/Documents` still runs, while its sibling folders stay denied, also to a grant.
fn user_denies_for_turn(
    entries: impl IntoIterator<Item = PathBuf>,
    keep: &[PathBuf],
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut denied = Vec::new();
    let mut roots = Vec::new();
    for entry in entries {
        if keep.iter().any(|path| path.starts_with(&entry)) {
            denied.extend(carve_deny(&entry, keep));
            roots.push(entry);
        } else {
            denied.push(entry);
        }
    }
    (denied, roots)
}

/// Adds the user deny list and the CLI run mode to a planned CLI turn.
///
/// User entries that contain the session's workspace root or the Bot's own workspace stay
/// denied except that workspace (see [`user_denies_for_turn`]).
///
/// Fails (the turn is blocked) when the deny list cannot be read: never run with a partial list.
pub(crate) async fn apply_to_cli_turn(
    shared: &RuntimeShared,
    request: &mut TurnRequest,
    bot: Option<&BotManifest>,
    bot_workspace: Option<&Path>,
    workspace_root: &Path,
) -> Result<(), String> {
    let repo = shared.db.sandbox_policy();
    let user_entries = repo
        .list_denies()
        .await
        .map_err(|e| format!("Agent run blocked: could not load the sandbox deny list ({e})"))?;
    let node_default = repo
        .cli_mode_default()
        .await
        .map_err(|e| format!("Agent run blocked: could not load the CLI run mode ({e})"))?;

    let user_home = shared.config.user_home.as_deref();
    let keep_reachable: Vec<PathBuf> = std::iter::once(workspace_root)
        .chain(bot_workspace)
        .map(canonicalize_best_effort)
        .collect();
    let entries: Vec<PathBuf> = user_entries
        .iter()
        .filter_map(|entry| expand_deny_path(&entry.path, user_home))
        .map(|path| canonicalize_best_effort(&path))
        .collect();
    let (user_denied, roots) = user_denies_for_turn(entries, &keep_reachable);
    for root in &roots {
        tracing::info!(
            entry = %root.display(),
            session_id = %request.principal.session_id,
            "deny entry contains this session's workspace; denied except that workspace"
        );
    }
    let mut denied = std::mem::take(&mut request.denied_paths);
    denied.extend(user_denied);
    request.denied_paths = dedup_paths(denied);
    request.deny_roots.extend(roots);

    let kernel_sandbox = shared
        .sandbox
        .as_ref()
        .is_ok_and(|runner| is_kernel_sandbox_backend(runner.name()));
    let mode = effective_cli_mode(bot, node_default);
    request.skip_permission_prompts = kernel_sandbox && mode == CliMode::FullAccess;
    Ok(())
}

async fn audit(
    db: &StorageDb,
    actor: &str,
    action_kind: &str,
    target: &str,
    details: serde_json::Value,
) -> Result<(), StorageError> {
    db.audit()
        .insert_audit_log(&NewAuditLog {
            timestamp_ms: chrono::Utc::now().timestamp_millis(),
            actor: actor.to_owned(),
            action_kind: action_kind.to_owned(),
            target: target.to_owned(),
            decision: "applied".to_owned(),
            details,
        })
        .await
        .map(|_| ())
}

/// Adds (or re-notes) a user deny entry and records an audit event.
pub async fn add_user_deny(
    db: &StorageDb,
    actor: &str,
    path: &str,
    note: &str,
) -> Result<DenyUpsert, StorageError> {
    let upsert = db.sandbox_policy().upsert_deny(path, note).await?;
    let kind = if upsert.created {
        AUDIT_DENY_ADD
    } else {
        AUDIT_DENY_NOTE
    };
    audit(
        db,
        actor,
        kind,
        &upsert.record.path,
        serde_json::json!({ "note": upsert.record.note }),
    )
    .await?;
    Ok(upsert)
}

/// Removes a user deny entry and records an audit event. Returns the removed entry.
pub async fn remove_user_deny(
    db: &StorageDb,
    actor: &str,
    path: &str,
) -> Result<Option<SandboxDenyRecord>, StorageError> {
    let removed = db.sandbox_policy().remove_deny(path).await?;
    if let Some(rec) = &removed {
        audit(
            db,
            actor,
            AUDIT_DENY_REMOVE,
            &rec.path,
            serde_json::json!({ "note": rec.note, "origin": rec.origin }),
        )
        .await?;
    }
    Ok(removed)
}

/// Sets the node-wide default CLI mode and records an audit event. Returns the previous mode.
pub async fn set_cli_mode_default(
    db: &StorageDb,
    actor: &str,
    mode: CliMode,
) -> Result<CliMode, StorageError> {
    let previous = db.sandbox_policy().set_cli_mode_default(mode).await?;
    if previous != mode {
        audit(
            db,
            actor,
            AUDIT_CLI_MODE_SET,
            "cli_mode_default",
            serde_json::json!({ "from": previous.as_str(), "to": mode.as_str() }),
        )
        .await?;
    }
    Ok(previous)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{denied_paths_for_bot, DEFAULT_STANDALONE_HARNESS};

    impl PathCheck {
        fn per_project_hint(&self) -> bool {
            self.explanation.contains("sessions in this Project")
        }
    }

    fn test_paths(tmp: &Path) -> (SandboxPolicyPaths, RuntimeConfig) {
        let home = tmp.join("home");
        let bs_home = home.join(".bot-swarm");
        let config = RuntimeConfig {
            bot_swarm_home: bs_home.clone(),
            user_home: Some(home.clone()),
            mcp_socket_path: None,
            bot_swarm_bin: PathBuf::from("/bin/echo"),
            search_path: Vec::new(),
            default_harness: DEFAULT_STANDALONE_HARNESS.to_owned(),
            mcp_config_dir: tmp.join("mcp"),
            session_tmp_root: tmp.join("sess"),
        };
        (SandboxPolicyPaths::from_config(&config), config)
    }

    #[test]
    fn core_entries_cover_every_path_the_runtime_denies() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (paths, config) = test_paths(tmp.path());
        let own = config.bot_swarm_home.join("bots").join("main");
        std::fs::create_dir_all(&own).expect("own");
        let core: Vec<PathBuf> = core_deny_entries(&paths)
            .iter()
            .map(|e| canonicalize_best_effort(Path::new(&e.path)))
            .collect();
        for denied in denied_paths_for_bot(&config, Some(&own), &own, &[]) {
            let denied = canonicalize_best_effort(&denied);
            assert!(
                core.iter().any(|c| denied.starts_with(c)),
                "`{}` is denied at run time but missing from the Settings core list",
                denied.display()
            );
        }
        assert!(core_deny_entries(&paths)
            .iter()
            .all(|e| !e.reason.is_empty()));
        // Reasons are shown in Settings: no runs of spaces from a broken string literal.
        for entry in core_deny_entries(&paths) {
            assert!(
                !entry.reason.contains("  "),
                "reason has stray spaces: {:?}",
                entry.reason
            );
        }
    }

    /// Review-3 S-M8: a deny entry that contains the workspace is kept for everything else in
    /// it, and no grant can open a sibling folder, also one created after the turn started.
    #[test]
    fn a_deny_entry_around_the_workspace_still_denies_its_siblings() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let documents = tmp.path().join("Documents");
        let workspace = documents.join("work").join("app");
        let sibling = documents.join("taxes");
        let near = documents.join("work").join("other");
        for dir in [&workspace, &sibling, &near] {
            std::fs::create_dir_all(dir)?;
        }
        let c = |p: &Path| canonicalize_best_effort(p);
        let kube = c(&tmp.path().join(".kube"));
        let keep = vec![c(&workspace)];
        let (denied, roots) = user_denies_for_turn(vec![c(&documents), kube.clone()], &keep);
        assert!(denied.contains(&c(&sibling)), "{denied:?}");
        assert!(denied.contains(&c(&near)), "{denied:?}");
        assert!(denied.contains(&kube));
        assert!(
            !denied
                .iter()
                .any(|d| c(&workspace).starts_with(d) || d.starts_with(c(&workspace))),
            "the workspace stays reachable: {denied:?}"
        );
        assert_eq!(roots, vec![c(&documents)]);

        // The kernel refuses a grant for a sibling folder, also one made after the deny list.
        let later = documents.join("later");
        std::fs::create_dir_all(&later)?;
        let kernel = bs_security::SecurityKernel::new(std::sync::Arc::new(
            bs_security::SystemExtensionHost::new(Vec::new()),
        ));
        let session_tmp = tmp.path().join("tmp");
        let socket_dir = tmp.path().join("s");
        let ctx = bs_security::SessionSecurityContext {
            session_id: bs_proto::SessionId::new("sess_deny"),
            session_kind: bs_proto::SessionKind::Chat,
            bot_id: None,
            bot_name: None,
            project_id: None,
            workspace_root: workspace.clone(),
            trusted_git_common_dir: None,
            session_dir: bs_security::SecurityKernel::session_dir(&socket_dir),
            session_tmp: session_tmp.clone(),
            socket_dir,
            network: Default::default(),
            gateway: None,
            enabled_extensions: Default::default(),
            extension_grants: Default::default(),
        };
        let grant = |path: &Path| bs_security::Grant {
            what: bs_security::AccessRequest::Path {
                path: path.to_path_buf(),
                write: false,
            },
            scope: bs_security::GrantScope::Bot,
        };
        let plan = kernel.plan_session(
            &ctx,
            bs_security::BaseGrants {
                denied,
                deny_roots: roots,
                session_tmp,
                grants: bs_security::GrantSet::new(vec![grant(&later), grant(&sibling)]),
                ..Default::default()
            },
            &|_| false,
        )?;
        assert!(!plan.readable.contains(&later) && !plan.readable.contains(&sibling));
        Ok(())
    }

    #[test]
    fn expand_deny_path_handles_home_and_absolute_entries() {
        let home = Path::new("/Users/tester");
        assert_eq!(
            expand_deny_path("~/.kube", Some(home)),
            Some(PathBuf::from("/Users/tester/.kube"))
        );
        assert_eq!(
            expand_deny_path("/opt/x", None),
            Some(PathBuf::from("/opt/x"))
        );
        assert_eq!(expand_deny_path("~/.kube", None), None);
        assert_eq!(expand_deny_path("relative", Some(home)), None);
    }

    #[test]
    fn cli_mode_prefers_bot_override_and_defaults_to_full_access() {
        assert_eq!(CliMode::default(), CliMode::FullAccess);
        assert_eq!(
            effective_cli_mode(None, CliMode::FullAccess),
            CliMode::FullAccess
        );
        let mut manifest = BotManifest {
            id: None,
            name: "x".to_owned(),
            role: None,
            harness: "cli:codex".to_owned(),
            max_concurrent_sessions: 1,
            triggers: Vec::new(),
            allowed_secrets: Vec::new(),
            cli_mode: Some(CliMode::CliDefault),
            model: None,
            effort: None,
            coordinator: false,
        };
        assert_eq!(
            effective_cli_mode(Some(&manifest), CliMode::FullAccess),
            CliMode::CliDefault
        );
        manifest.cli_mode = None;
        assert_eq!(
            effective_cli_mode(Some(&manifest), CliMode::CliDefault),
            CliMode::CliDefault
        );
        assert!(is_kernel_sandbox_backend("nono"));
        assert!(is_kernel_sandbox_backend("macos_seatbelt"));
        assert!(!is_kernel_sandbox_backend("direct_unsandboxed_test"));
        assert!(!is_kernel_sandbox_backend("direct_unsandboxed_test"));
    }

    #[tokio::test]
    async fn check_path_reports_core_user_and_allowed_paths_and_changes_are_audited(
    ) -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let (paths, _config) = test_paths(tmp.path());
        let db = StorageDb::open_in_memory().await?;

        let ssh = check_path(&db, &paths, "~/.ssh/id_ed25519").await?;
        assert!(ssh.denied);
        assert_eq!(ssh.source, Some(DenySource::Core));

        let sibling = check_path(&db, &paths, "~/.bot-swarm/bots/reviewer/SOUL.md").await?;
        assert!(sibling.denied && sibling.explanation.contains("except the Bot"));

        let context =
            check_path(&db, &paths, "~/.bot-swarm/projects/proj_a/context/notes.md").await?;
        assert!(context.denied && context.per_project_hint());
        let worktree = check_path(&db, &paths, "~/.bot-swarm/worktrees/proj_a/x").await?;
        assert!(worktree.denied && !worktree.per_project_hint());

        let kube = check_path(&db, &paths, "~/.kube/config").await?;
        assert!(kube.denied, "seeded user entry must deny ~/.kube");
        assert_eq!(kube.source, Some(DenySource::User));
        assert_eq!(kube.matched_entry.as_deref(), Some("~/.kube"));

        let free = check_path(&db, &paths, "~/work/project/src/main.rs").await?;
        assert!(!free.denied);
        assert!(check_path(&db, &paths, "relative/path").await.is_err());

        add_user_deny(&db, "test", "~/work/project/secrets", "client keys").await?;
        let secret = check_path(&db, &paths, "~/work/project/secrets/a.pem").await?;
        assert!(secret.denied);
        assert_eq!(secret.reason.as_deref(), Some("client keys"));

        assert!(remove_user_deny(&db, "test", "~/.kube").await?.is_some());
        assert!(!check_path(&db, &paths, "~/.kube/config").await?.denied);
        assert_eq!(
            set_cli_mode_default(&db, "test", CliMode::CliDefault).await?,
            CliMode::FullAccess
        );

        let kinds: Vec<String> = db
            .audit()
            .list_audit_logs(None, None)
            .await?
            .into_iter()
            .map(|r| r.action_kind)
            .collect();
        assert!(kinds.contains(&AUDIT_DENY_ADD.to_owned()));
        assert!(kinds.contains(&AUDIT_DENY_REMOVE.to_owned()));
        assert!(kinds.contains(&AUDIT_CLI_MODE_SET.to_owned()));
        Ok(())
    }
}
