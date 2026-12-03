//! Sandboxed built-in workspace tools (`fs_read`, `fs_edit`, `glob`, `grep`, `exec`) (`T3.6`).

use crate::error::{HarnessError, Result};
use crate::runner::CancellationToken;
use bs_mcp::{CallToolResult, McpSessionPrincipal, McpToolDefinition};
use bs_proto::{PolicyAction, PolicyDecision, PolicyGate};
use bs_sandbox::{SandboxRunner, SandboxSpec, StreamScrubber, TextScrubber};
use bs_vault::{ChunkScrubber, SecretScrubber};
use globset::Glob;
use regex::Regex;
use serde::Deserialize;
use serde_json::json;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use walkdir::WalkDir;

pub const BUILTIN_FS_READ: &str = "fs_read";
pub const BUILTIN_FS_EDIT: &str = "fs_edit";
pub const BUILTIN_GLOB: &str = "glob";
pub const BUILTIN_GREP: &str = "grep";
pub const BUILTIN_EXEC: &str = "exec";

/// Adapter bridging [`SecretScrubber`] (`bs-vault`) to [`bs_sandbox::TextScrubber`].
#[derive(Clone)]
pub struct SecretScrubberAdapter(pub Arc<SecretScrubber>);

impl TextScrubber for SecretScrubberAdapter {
    fn scrub(&self, text: &str) -> String {
        self.0.scrub_str(text)
    }

    fn stream(&self) -> Option<Box<dyn StreamScrubber>> {
        Some(Box::new(ChunkStream::new([Arc::clone(&self.0)])))
    }
}

/// Byte-level scrubbing of one child output stream through one or more vault scrubbers, in
/// order. A secret split across reads or lines is still found.
pub(crate) struct ChunkStream(Vec<ChunkScrubber>);

impl ChunkStream {
    pub(crate) fn new(scrubbers: impl IntoIterator<Item = Arc<SecretScrubber>>) -> Self {
        Self(scrubbers.into_iter().map(ChunkScrubber::new).collect())
    }
}

impl StreamScrubber for ChunkStream {
    fn push(&mut self, chunk: &[u8]) -> Vec<u8> {
        let mut data = chunk.to_vec();
        for stage in &mut self.0 {
            data = stage.push(&data);
        }
        data
    }

    fn finish(&mut self) -> Vec<u8> {
        let mut carry = Vec::new();
        for stage in &mut self.0 {
            let mut out = stage.push(&carry);
            out.extend(stage.finish());
            carry = out;
        }
        carry
    }
}

/// Search path of an `exec` command when the runtime sets none.
const DEFAULT_EXEC_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

/// Host variables an `exec` command may see when the runtime does not set them. None of them
/// carries a credential.
const EXEC_INHERITED_ENV: &[&str] = &[
    "HOME", "USER", "LOGNAME", "SHELL", "LANG", "LC_ALL", "LC_CTYPE", "TERM", "TZ",
];

/// Credential variables removed from an `exec` command's environment as defence in depth (the
/// environment is already cleared). A value the runtime set on purpose in `extra_env` stays.
const EXEC_CREDENTIAL_ENV: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "OPENAI_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GITLAB_TOKEN",
    "NPM_TOKEN",
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "AZURE_CLIENT_SECRET",
    "SSH_AUTH_SOCK",
    "BS_VAULT_PASSPHRASE",
];

/// Builds the environment of a built-in `exec` command: it starts empty, gets a safe `PATH` and
/// a few non-secret host variables, then what the runtime planned for the session
/// (`extra_env`). Nothing else from the daemon's own environment passes (S-H5).
fn apply_exec_env(spec: &mut SandboxSpec, extra_env: &HashMap<String, String>) {
    spec.clear_env = true;
    spec.env
        .insert("PATH".to_owned(), DEFAULT_EXEC_PATH.to_owned());
    for name in EXEC_INHERITED_ENV {
        if let Ok(value) = std::env::var(name) {
            spec.env.insert((*name).to_owned(), value);
        }
    }
    spec.env
        .extend(extra_env.iter().map(|(k, v)| (k.clone(), v.clone())));
    spec.env_remove.extend(
        EXEC_CREDENTIAL_ENV
            .iter()
            .filter(|name| !spec.env.contains_key(**name))
            .map(|name| (*name).to_owned()),
    );
}

/// Returns `true` if `name` is one of the 5 built-in workspace tools.
pub fn is_builtin_tool(name: &str) -> bool {
    matches!(
        name,
        BUILTIN_FS_READ | BUILTIN_FS_EDIT | BUILTIN_GLOB | BUILTIN_GREP | BUILTIN_EXEC
    )
}

/// Tool schema descriptors for all built-in workspace tools.
pub fn builtin_tool_definitions() -> Vec<McpToolDefinition> {
    vec![
        McpToolDefinition {
            name: BUILTIN_FS_READ.to_owned(),
            description: "Read a file inside the workspace root with optional line range."
                .to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "start_line": { "type": "integer", "minimum": 1 },
                    "end_line": { "type": "integer", "minimum": 1 }
                },
                "required": ["path"]
            }),
        },
        McpToolDefinition {
            name: BUILTIN_FS_EDIT.to_owned(),
            description: "Replace exact text inside a file within the workspace root.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "target": { "type": "string" },
                    "replacement": { "type": "string" }
                },
                "required": ["path", "target", "replacement"]
            }),
        },
        McpToolDefinition {
            name: BUILTIN_GLOB.to_owned(),
            description: "Find files matching a glob pattern inside the workspace root.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "pattern": { "type": "string" },
                    "max_results": { "type": "integer", "minimum": 1 }
                },
                "required": ["pattern"]
            }),
        },
        McpToolDefinition {
            name: BUILTIN_GREP.to_owned(),
            description: "Search file contents matching a regex inside the workspace root."
                .to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "pattern": { "type": "string" },
                    "glob": { "type": "string" },
                    "max_matches": { "type": "integer", "minimum": 1 }
                },
                "required": ["pattern"]
            }),
        },
        McpToolDefinition {
            name: BUILTIN_EXEC.to_owned(),
            description: "Execute a command inside the OS sandbox rooted at the workspace."
                .to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "program": { "type": "string" },
                    "args": { "type": "array", "items": { "type": "string" } },
                    "cwd": { "type": "string" }
                },
                "required": ["program"]
            }),
        },
    ]
}

/// Execution environment passed to built-in workspace tools.
pub struct BuiltinToolContext<'a> {
    pub workspace_root: &'a Path,
    pub principal: &'a McpSessionPrincipal,
    pub policy_gate: &'a dyn PolicyGate,
    pub sandbox_runner: &'a dyn SandboxRunner,
    pub scrubber: &'a Arc<SecretScrubber>,
    pub denied_paths: &'a [PathBuf],
    pub extra_env: &'a HashMap<String, String>,
    pub allow_network: bool,
    /// Cancels a running `exec`: its whole process group is killed.
    pub cancel: CancellationToken,
}

#[derive(Debug, Deserialize)]
struct FsReadArgs {
    path: String,
    #[serde(default)]
    start_line: Option<usize>,
    #[serde(default)]
    end_line: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct FsEditArgs {
    path: String,
    target: String,
    replacement: String,
}

#[derive(Debug, Deserialize)]
struct GlobArgs {
    pattern: String,
    #[serde(default)]
    max_results: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct GrepArgs {
    pattern: String,
    #[serde(default)]
    glob: Option<String>,
    #[serde(default)]
    max_matches: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct ExecArgs {
    program: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    cwd: Option<String>,
}

/// Resolves `requested` inside `workspace_root`, rejecting any path traversal or symlink escape.
pub fn resolve_contained_path(workspace_root: &Path, requested: &str) -> Result<PathBuf> {
    if requested.trim().is_empty() || requested.contains('\0') {
        return Err(HarnessError::PathTraversalDenied(
            "empty or invalid path".to_owned(),
        ));
    }

    let canonical_root = std::fs::canonicalize(workspace_root).map_err(|err| {
        HarnessError::PathTraversalDenied(format!(
            "cannot canonicalize workspace root `{}`: {err}",
            workspace_root.display()
        ))
    })?;

    let req_path = Path::new(requested);
    let candidate = if req_path.is_absolute() {
        req_path.to_path_buf()
    } else {
        // Lexically ensure relative components never climb above workspace_root.
        let mut depth: isize = 0;
        for comp in req_path.components() {
            match comp {
                Component::CurDir => {}
                Component::Normal(_) => depth += 1,
                Component::ParentDir => {
                    depth -= 1;
                    if depth < 0 {
                        return Err(HarnessError::PathTraversalDenied(format!(
                            "path `{requested}` escapes workspace root"
                        )));
                    }
                }
                Component::RootDir | Component::Prefix(_) => {
                    return Err(HarnessError::PathTraversalDenied(format!(
                        "disallowed path component in `{requested}`"
                    )));
                }
            }
        }
        canonical_root.join(req_path)
    };

    if candidate.exists() {
        let canonical = std::fs::canonicalize(&candidate).map_err(|err| {
            HarnessError::PathTraversalDenied(format!("cannot canonicalize `{requested}`: {err}"))
        })?;
        if !canonical.starts_with(&canonical_root) {
            return Err(HarnessError::PathTraversalDenied(format!(
                "path `{requested}` resolves outside workspace root"
            )));
        }
        return Ok(canonical);
    }

    // For a non-existent path, verify its deepest existing ancestor stays inside workspace_root.
    let mut ancestor = candidate.as_path();
    let mut suffix = Vec::new();
    while !ancestor.exists() {
        let Some(name) = ancestor.file_name() else {
            return Err(HarnessError::PathTraversalDenied(format!(
                "path `{requested}` has no valid ancestor inside workspace root"
            )));
        };
        suffix.push(name.to_os_string());
        ancestor = ancestor.parent().ok_or_else(|| {
            HarnessError::PathTraversalDenied(format!("path `{requested}` escapes workspace root"))
        })?;
    }

    let mut resolved = std::fs::canonicalize(ancestor).map_err(|err| {
        HarnessError::PathTraversalDenied(format!("cannot canonicalize `{requested}`: {err}"))
    })?;
    if !resolved.starts_with(&canonical_root) {
        return Err(HarnessError::PathTraversalDenied(format!(
            "path `{requested}` resolves outside workspace root"
        )));
    }
    for part in suffix.into_iter().rev() {
        resolved.push(part);
    }
    Ok(resolved)
}

fn check_policy(
    gate: &dyn PolicyGate,
    principal: &McpSessionPrincipal,
    action: PolicyAction,
) -> Result<()> {
    let ctx = principal.to_policy_context();
    match gate.check(&ctx, &action) {
        PolicyDecision::Allow => Ok(()),
        PolicyDecision::Deny { reason } => Err(HarnessError::PolicyDenied(reason)),
        PolicyDecision::RequireUserApproval { prompt } => Err(HarnessError::PolicyDenied(format!(
            "user approval required: {prompt}"
        ))),
    }
}

/// Executes a built-in workspace tool (`fs_read`, `fs_edit`, `glob`, `grep`, `exec`).
pub async fn execute_builtin_tool(
    ctx: &BuiltinToolContext<'_>,
    name: &str,
    arguments: serde_json::Value,
) -> Result<CallToolResult> {
    check_policy(
        ctx.policy_gate,
        ctx.principal,
        PolicyAction::ToolCall {
            tool_name: name.to_owned(),
        },
    )?;

    let normalized_args = if arguments.is_null() {
        serde_json::Value::Object(serde_json::Map::new())
    } else {
        arguments
    };

    match name {
        BUILTIN_FS_READ => {
            let args: FsReadArgs = serde_json::from_value(normalized_args).map_err(|err| {
                HarnessError::ToolExecution(format!("invalid fs_read args: {err}"))
            })?;
            run_fs_read(ctx, args).await
        }
        BUILTIN_FS_EDIT => {
            let args: FsEditArgs = serde_json::from_value(normalized_args).map_err(|err| {
                HarnessError::ToolExecution(format!("invalid fs_edit args: {err}"))
            })?;
            run_fs_edit(ctx, args).await
        }
        BUILTIN_GLOB => {
            let args: GlobArgs = serde_json::from_value(normalized_args)
                .map_err(|err| HarnessError::ToolExecution(format!("invalid glob args: {err}")))?;
            run_glob(ctx, args).await
        }
        BUILTIN_GREP => {
            let args: GrepArgs = serde_json::from_value(normalized_args)
                .map_err(|err| HarnessError::ToolExecution(format!("invalid grep args: {err}")))?;
            run_grep(ctx, args).await
        }
        BUILTIN_EXEC => {
            let args: ExecArgs = serde_json::from_value(normalized_args)
                .map_err(|err| HarnessError::ToolExecution(format!("invalid exec args: {err}")))?;
            run_exec(ctx, args).await
        }
        other => Err(HarnessError::ToolExecution(format!(
            "unknown built-in tool `{other}`"
        ))),
    }
}

async fn run_fs_read(ctx: &BuiltinToolContext<'_>, args: FsReadArgs) -> Result<CallToolResult> {
    let root = ctx.workspace_root.to_path_buf();
    let scrubber = Arc::clone(ctx.scrubber);
    let req_path = args.path.clone();

    let payload = tokio::task::spawn_blocking(move || -> Result<serde_json::Value> {
        let resolved = resolve_contained_path(&root, &req_path)?;
        let raw = std::fs::read_to_string(&resolved)?;
        let scrubbed = scrubber.scrub_str(&raw);
        let lines: Vec<&str> = scrubbed.lines().collect();
        let total_lines = lines.len();

        let content = match (args.start_line, args.end_line) {
            (None, None) => scrubbed,
            (start, end) => {
                let start_idx = start.unwrap_or(1).saturating_sub(1).min(total_lines);
                let end_idx = end.unwrap_or(total_lines).min(total_lines);
                if start_idx >= end_idx {
                    String::new()
                } else {
                    lines[start_idx..end_idx].join("\n")
                }
            }
        };

        Ok(json!({
            "path": req_path,
            "content": content,
            "total_lines": total_lines,
        }))
    })
    .await
    .map_err(|err| HarnessError::ToolExecution(format!("fs_read task failed: {err}")))??;

    Ok(CallToolResult::json(&payload)?)
}

async fn run_fs_edit(ctx: &BuiltinToolContext<'_>, args: FsEditArgs) -> Result<CallToolResult> {
    let root = ctx.workspace_root.to_path_buf();
    let req_path = args.path.clone();

    let payload = tokio::task::spawn_blocking(move || -> Result<serde_json::Value> {
        let resolved = resolve_contained_path(&root, &req_path)?;
        let existing = std::fs::read_to_string(&resolved)?;
        if args.target.is_empty() {
            return Err(HarnessError::ToolExecution(
                "fs_edit target cannot be empty".to_owned(),
            ));
        }
        let occurrences = existing.matches(&args.target).count();
        if occurrences == 0 {
            return Err(HarnessError::ToolExecution(format!(
                "fs_edit target text not found in `{req_path}`"
            )));
        }
        let updated = existing.replace(&args.target, &args.replacement);
        std::fs::write(&resolved, updated)?;
        Ok(json!({
            "path": req_path,
            "replacements": occurrences,
        }))
    })
    .await
    .map_err(|err| HarnessError::ToolExecution(format!("fs_edit task failed: {err}")))??;

    Ok(CallToolResult::json(&payload)?)
}

async fn run_glob(ctx: &BuiltinToolContext<'_>, args: GlobArgs) -> Result<CallToolResult> {
    let root = ctx.workspace_root.to_path_buf();
    let max_results = args.max_results.unwrap_or(200);
    let matcher = Glob::new(&args.pattern)
        .map_err(|err| HarnessError::ToolExecution(format!("invalid glob pattern: {err}")))?
        .compile_matcher();

    let payload = tokio::task::spawn_blocking(move || -> Result<serde_json::Value> {
        let canonical_root = std::fs::canonicalize(&root)?;
        let mut matches = Vec::new();

        for entry in WalkDir::new(&canonical_root).follow_links(false) {
            let entry = match entry {
                Ok(e) => e,
                Err(_) => continue,
            };
            if !entry.file_type().is_file() {
                continue;
            }
            let Ok(rel) = entry.path().strip_prefix(&canonical_root) else {
                continue;
            };
            if matcher.is_match(rel) {
                matches.push(rel.to_string_lossy().into_owned());
                if matches.len() >= max_results {
                    break;
                }
            }
        }
        matches.sort();
        Ok(json!({ "files": matches }))
    })
    .await
    .map_err(|err| HarnessError::ToolExecution(format!("glob task failed: {err}")))??;

    Ok(CallToolResult::json(&payload)?)
}

async fn run_grep(ctx: &BuiltinToolContext<'_>, args: GrepArgs) -> Result<CallToolResult> {
    let root = ctx.workspace_root.to_path_buf();
    let scrubber = Arc::clone(ctx.scrubber);
    let max_matches = args.max_matches.unwrap_or(100);
    let regex = Regex::new(&args.pattern)
        .map_err(|err| HarnessError::ToolExecution(format!("invalid grep regex: {err}")))?;
    let glob_matcher = args
        .glob
        .as_deref()
        .map(|g| {
            Glob::new(g)
                .map(|compiled| compiled.compile_matcher())
                .map_err(|err| HarnessError::ToolExecution(format!("invalid grep glob: {err}")))
        })
        .transpose()?;

    let payload = tokio::task::spawn_blocking(move || -> Result<serde_json::Value> {
        let canonical_root = std::fs::canonicalize(&root)?;
        let mut hits = Vec::new();

        'walk: for entry in WalkDir::new(&canonical_root).follow_links(false) {
            let entry = match entry {
                Ok(e) => e,
                Err(_) => continue,
            };
            if !entry.file_type().is_file() {
                continue;
            }
            let Ok(rel) = entry.path().strip_prefix(&canonical_root) else {
                continue;
            };
            if let Some(ref matcher) = glob_matcher {
                if !matcher.is_match(rel) {
                    continue;
                }
            }

            let Ok(content) = std::fs::read_to_string(entry.path()) else {
                continue;
            };
            for (idx, line) in content.lines().enumerate() {
                if regex.is_match(line) {
                    hits.push(json!({
                        "path": rel.to_string_lossy(),
                        "line": idx + 1,
                        "text": scrubber.scrub_str(line),
                    }));
                    if hits.len() >= max_matches {
                        break 'walk;
                    }
                }
            }
        }

        Ok(json!({ "matches": hits }))
    })
    .await
    .map_err(|err| HarnessError::ToolExecution(format!("grep task failed: {err}")))??;

    Ok(CallToolResult::json(&payload)?)
}

async fn run_exec(ctx: &BuiltinToolContext<'_>, args: ExecArgs) -> Result<CallToolResult> {
    let canonical_root = std::fs::canonicalize(ctx.workspace_root).map_err(|err| {
        HarnessError::PathTraversalDenied(format!(
            "cannot canonicalize workspace root `{}`: {err}",
            ctx.workspace_root.display()
        ))
    })?;

    let resolved_cwd = match args.cwd.as_deref() {
        Some(rel) => resolve_contained_path(&canonical_root, rel)?,
        None => canonical_root.clone(),
    };

    check_policy(
        ctx.policy_gate,
        ctx.principal,
        PolicyAction::ExecSpawn {
            binary: args.program.clone(),
            cwd: resolved_cwd.clone(),
        },
    )?;

    let mut spec = SandboxSpec::new(resolved_cwd);
    spec.readable_paths.push(canonical_root.clone());
    spec.writable_paths.push(canonical_root);
    spec.denied_paths.extend(ctx.denied_paths.iter().cloned());
    spec.allow_network = ctx.allow_network;
    apply_exec_env(&mut spec, ctx.extra_env);

    let scrubber: Arc<dyn TextScrubber> = Arc::new(SecretScrubberAdapter(Arc::clone(ctx.scrubber)));
    let cancel = ctx.cancel.clone();
    if cancel.is_cancelled() {
        return Err(HarnessError::Cancelled);
    }
    let child = ctx
        .sandbox_runner
        .spawn(&spec, Path::new(&args.program), &args.args, scrubber)
        .await?;
    // On cancel the output future is dropped with the child handle, which kills the child's
    // whole process group (a `sleep` or a server the command started included).
    let output = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(HarnessError::Cancelled),
        output = child.wait_with_output() => output?,
    };

    let payload = json!({
        "exit_code": output.exit_code,
        "stdout": output.stdout,
        "stderr": output.stderr,
    });
    Ok(CallToolResult::json(&payload)?)
}

#[cfg(test)]
mod tests {
    //! The built-in tools beyond the S-H5 environment and R1 cancel tests in `lib.rs`:
    //! containment (`..`, absolute paths, symlinks), arguments, limits, scrubbing and policy.
    use super::*;
    use crate::tests::{test_principal, AllowAllPolicy};
    use anyhow::{Context, Result};
    use bs_proto::{PolicyCheckContext, SessionKind};
    use bs_sandbox::DirectUnsandboxedTestRunner;
    use bs_vault::InMemorySecretStore;
    use bs_vault::SecretStore;
    use serde_json::Value;
    use std::sync::Mutex;
    use tempfile::TempDir;

    const FILE_SECRET: &str = "pw-in-a-file-0123456789";

    /// Denies what `deny` matches and records every action it was asked about.
    struct RecordingGate {
        deny: fn(&PolicyAction) -> Option<PolicyDecision>,
        seen: Mutex<Vec<PolicyAction>>,
    }

    impl RecordingGate {
        fn new(deny: fn(&PolicyAction) -> Option<PolicyDecision>) -> Self {
            Self {
                deny,
                seen: Mutex::new(Vec::new()),
            }
        }
    }

    impl PolicyGate for RecordingGate {
        fn check(&self, _ctx: &PolicyCheckContext, action: &PolicyAction) -> PolicyDecision {
            self.seen
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(action.clone());
            (self.deny)(action).unwrap_or(PolicyDecision::Allow)
        }
    }

    struct Env {
        outside: TempDir,
        workspace: TempDir,
        scrubber: Arc<SecretScrubber>,
        principal: McpSessionPrincipal,
        runner: DirectUnsandboxedTestRunner,
        env: HashMap<String, String>,
    }

    fn env() -> Result<Env> {
        let outside = TempDir::new()?;
        std::fs::write(outside.path().join("secret.txt"), "outside secret\n")?;
        std::fs::create_dir_all(outside.path().join("dir"))?;
        std::fs::write(outside.path().join("dir/leak.rs"), "fn leak() {}\n")?;

        let workspace = TempDir::new()?;
        let root = workspace.path();
        std::fs::create_dir_all(root.join("src/nested"))?;
        std::fs::write(root.join("src/lib.rs"), "fn a() {}\nfn b() {}\nfn c() {}\n")?;
        std::fs::write(root.join("src/nested/mod.rs"), "fn d() {}\n")?;
        std::fs::write(root.join("README.md"), format!("password: {FILE_SECRET}\n"))?;
        std::os::unix::fs::symlink(outside.path().join("secret.txt"), root.join("link.txt"))?;
        std::os::unix::fs::symlink(outside.path().join("dir"), root.join("linkdir"))?;

        let store = InMemorySecretStore::new();
        store.put_secret("file_pw", FILE_SECRET.to_owned().into())?;
        Ok(Env {
            outside,
            workspace,
            scrubber: Arc::new(SecretScrubber::from_store(&store)?),
            principal: test_principal(SessionKind::Task),
            runner: DirectUnsandboxedTestRunner::new_for_tests(),
            env: HashMap::new(),
        })
    }

    fn ctx<'a>(env: &'a Env, gate: &'a dyn PolicyGate) -> BuiltinToolContext<'a> {
        BuiltinToolContext {
            workspace_root: env.workspace.path(),
            principal: &env.principal,
            policy_gate: gate,
            sandbox_runner: &env.runner,
            scrubber: &env.scrubber,
            denied_paths: &[],
            extra_env: &env.env,
            allow_network: false,
            cancel: CancellationToken::new(),
        }
    }

    async fn call(ctx: &BuiltinToolContext<'_>, name: &str, args: Value) -> Result<Value> {
        let res = execute_builtin_tool(ctx, name, args).await?;
        let text = res
            .content
            .iter()
            .map(|bs_mcp::McpContent::Text { text }| text.as_str())
            .collect::<String>();
        Ok(serde_json::from_str(&text)?)
    }

    #[test]
    fn containment_rejects_escapes_and_keeps_inner_paths() -> Result<()> {
        let env = env()?;
        let root = env.workspace.path();
        let canonical_root = std::fs::canonicalize(root)?;

        assert_eq!(
            resolve_contained_path(root, "src/./nested/../lib.rs")?,
            canonical_root.join("src/lib.rs")
        );
        // An absolute path inside the workspace is fine; a new file's parent must be inside.
        let abs = canonical_root.join("src/lib.rs");
        assert_eq!(resolve_contained_path(root, &abs.to_string_lossy())?, abs);
        assert_eq!(
            resolve_contained_path(root, "src/new/deeper/file.rs")?,
            canonical_root.join("src/new/deeper/file.rs")
        );

        for bad in [
            "",
            "  ",
            "a\0b",
            "..",
            "src/../../x",
            "/etc/passwd",
            // Symlinks out of the workspace, to a file and through a directory, existing or not.
            "link.txt",
            "linkdir/leak.rs",
            "linkdir/new_file.rs",
        ] {
            assert!(
                matches!(
                    resolve_contained_path(root, bad),
                    Err(HarnessError::PathTraversalDenied(_))
                ),
                "{bad:?} was allowed"
            );
        }
        let outside_abs = env.outside.path().join("secret.txt");
        assert!(resolve_contained_path(root, &outside_abs.to_string_lossy()).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn fs_read_slices_lines_and_scrubs_secrets() -> Result<()> {
        let env = env()?;
        let ctx = ctx(&env, &AllowAllPolicy);

        let whole = call(&ctx, BUILTIN_FS_READ, json!({ "path": "src/lib.rs" })).await?;
        assert_eq!(whole["content"], "fn a() {}\nfn b() {}\nfn c() {}\n");
        assert_eq!(whole["total_lines"], 3);

        let cases = [
            (
                json!({ "start_line": 2, "end_line": 3 }),
                "fn b() {}\nfn c() {}",
            ),
            (json!({ "start_line": 3 }), "fn c() {}"),
            (json!({ "end_line": 1 }), "fn a() {}"),
            (
                json!({ "start_line": 2, "end_line": 99 }),
                "fn b() {}\nfn c() {}",
            ),
            (json!({ "start_line": 3, "end_line": 2 }), ""),
            (json!({ "start_line": 50 }), ""),
        ];
        for (range, expected) in cases {
            let mut args = range.clone();
            args["path"] = json!("src/lib.rs");
            let out = call(&ctx, BUILTIN_FS_READ, args).await?;
            assert_eq!(out["content"], expected, "{range}");
        }

        let readme = call(&ctx, BUILTIN_FS_READ, json!({ "path": "README.md" })).await?;
        assert_eq!(readme["content"], "password: <REDACTED:file_pw>\n");

        let err = execute_builtin_tool(&ctx, BUILTIN_FS_READ, json!({ "path": "link.txt" }))
            .await
            .err()
            .context("read through a symlink out of the workspace")?;
        assert!(matches!(err, HarnessError::PathTraversalDenied(_)), "{err}");
        assert!(
            execute_builtin_tool(&ctx, BUILTIN_FS_READ, json!({ "path": "missing.txt" }))
                .await
                .is_err()
        );
        Ok(())
    }

    #[tokio::test]
    async fn fs_edit_replaces_every_match_and_refuses_bad_edits() -> Result<()> {
        let env = env()?;
        let ctx = ctx(&env, &AllowAllPolicy);
        let lib = env.workspace.path().join("src/lib.rs");

        let out = call(
            &ctx,
            BUILTIN_FS_EDIT,
            json!({ "path": "src/lib.rs", "target": "() {}", "replacement": "() { todo!() }" }),
        )
        .await?;
        assert_eq!(out["replacements"], 3);
        assert_eq!(
            std::fs::read_to_string(&lib)?,
            "fn a() { todo!() }\nfn b() { todo!() }\nfn c() { todo!() }\n"
        );

        let before = std::fs::read_to_string(&lib)?;
        for (args, expect) in [
            (
                json!({ "path": "src/lib.rs", "target": "absent", "replacement": "x" }),
                "target text not found",
            ),
            (
                json!({ "path": "src/lib.rs", "target": "", "replacement": "x" }),
                "target cannot be empty",
            ),
            (
                json!({ "path": "src/lib.rs", "target": "fn" }),
                "invalid fs_edit args",
            ),
        ] {
            let err = execute_builtin_tool(&ctx, BUILTIN_FS_EDIT, args.clone())
                .await
                .err()
                .with_context(|| format!("{args} was accepted"))?;
            assert!(err.to_string().contains(expect), "{err}");
        }
        assert_eq!(std::fs::read_to_string(&lib)?, before);

        let err = execute_builtin_tool(
            &ctx,
            BUILTIN_FS_EDIT,
            json!({ "path": "link.txt", "target": "outside", "replacement": "owned" }),
        )
        .await
        .err()
        .context("edit through a symlink out of the workspace")?;
        assert!(matches!(err, HarnessError::PathTraversalDenied(_)), "{err}");
        assert_eq!(
            std::fs::read_to_string(env.outside.path().join("secret.txt"))?,
            "outside secret\n"
        );
        Ok(())
    }

    #[tokio::test]
    async fn glob_and_grep_stay_in_the_workspace_and_honour_limits() -> Result<()> {
        let env = env()?;
        let ctx = ctx(&env, &AllowAllPolicy);

        // Symlinks are not followed: `linkdir/leak.rs` is not listed.
        let out = call(&ctx, BUILTIN_GLOB, json!({ "pattern": "**/*.rs" })).await?;
        assert_eq!(out["files"], json!(["src/lib.rs", "src/nested/mod.rs"]));
        let out = call(
            &ctx,
            BUILTIN_GLOB,
            json!({ "pattern": "**/*", "max_results": 1 }),
        )
        .await?;
        assert_eq!(out["files"].as_array().map(Vec::len), Some(1));
        let err = execute_builtin_tool(&ctx, BUILTIN_GLOB, json!({ "pattern": "a[" }))
            .await
            .err()
            .context("bad glob accepted")?;
        assert!(err.to_string().contains("invalid glob pattern"), "{err}");

        let out = call(&ctx, BUILTIN_GREP, json!({ "pattern": "^fn [bd]" })).await?;
        let mut hits: Vec<(String, u64)> = out["matches"]
            .as_array()
            .context("matches")?
            .iter()
            .map(|m| {
                (
                    m["path"].as_str().unwrap_or_default().to_owned(),
                    m["line"].as_u64().unwrap_or_default(),
                )
            })
            .collect();
        hits.sort();
        assert_eq!(
            hits,
            vec![
                ("src/lib.rs".to_owned(), 2),
                ("src/nested/mod.rs".to_owned(), 1)
            ]
        );
        let out = call(
            &ctx,
            BUILTIN_GREP,
            json!({ "pattern": "fn", "glob": "src/nested/*.rs" }),
        )
        .await?;
        assert_eq!(out["matches"].as_array().map(Vec::len), Some(1));
        let out = call(
            &ctx,
            BUILTIN_GREP,
            json!({ "pattern": "fn", "max_matches": 2 }),
        )
        .await?;
        assert_eq!(out["matches"].as_array().map(Vec::len), Some(2));
        // Matched lines are scrubbed; files behind symlinks are not read.
        let out = call(
            &ctx,
            BUILTIN_GREP,
            json!({ "pattern": "password|leak|outside" }),
        )
        .await?;
        assert_eq!(
            out["matches"],
            json!([{ "path": "README.md", "line": 1, "text": "password: <REDACTED:file_pw>" }])
        );
        assert!(
            execute_builtin_tool(&ctx, BUILTIN_GREP, json!({ "pattern": "(" }))
                .await
                .is_err()
        );
        // `null` arguments are an empty object, so the missing pattern is reported.
        let err = execute_builtin_tool(&ctx, BUILTIN_GREP, Value::Null)
            .await
            .err()
            .context("grep without a pattern")?;
        assert!(err.to_string().contains("invalid grep args"), "{err}");
        Ok(())
    }

    #[tokio::test]
    async fn exec_reports_exit_status_and_keeps_cwd_inside() -> Result<()> {
        let env = env()?;
        let ctx = ctx(&env, &AllowAllPolicy);

        let out = call(
            &ctx,
            BUILTIN_EXEC,
            json!({ "program": "sh", "args": ["-c", "pwd; echo oops >&2; exit 3"], "cwd": "src" }),
        )
        .await?;
        assert_eq!(out["exit_code"], 3);
        let cwd = std::fs::canonicalize(env.workspace.path().join("src"))?;
        assert_eq!(
            out["stdout"].as_str().map(str::trim),
            Some(cwd.to_string_lossy().as_ref())
        );
        assert_eq!(out["stderr"].as_str().map(str::trim), Some("oops"));

        for cwd in ["..", "linkdir", "/tmp"] {
            let err =
                execute_builtin_tool(&ctx, BUILTIN_EXEC, json!({ "program": "true", "cwd": cwd }))
                    .await
                    .err()
                    .with_context(|| format!("cwd {cwd} accepted"))?;
            assert!(matches!(err, HarnessError::PathTraversalDenied(_)), "{err}");
        }

        // A turn cancelled before the command starts does not start it.
        let cancelled = BuiltinToolContext {
            cancel: CancellationToken::new(),
            ..ctx
        };
        cancelled.cancel.cancel();
        let err = execute_builtin_tool(
            &cancelled,
            BUILTIN_EXEC,
            json!({ "program": "sh", "args": ["-c", "touch started"] }),
        )
        .await
        .err()
        .context("cancelled exec ran")?;
        assert!(matches!(err, HarnessError::Cancelled));
        assert!(!env.workspace.path().join("started").exists());
        Ok(())
    }

    #[tokio::test]
    async fn policy_is_checked_per_tool_and_per_exec() -> Result<()> {
        let env = env()?;

        // A denied tool name stops every built-in before it touches anything.
        let gate = RecordingGate::new(|a| match a {
            PolicyAction::ToolCall { tool_name } if tool_name == BUILTIN_FS_EDIT => {
                Some(PolicyDecision::Deny {
                    reason: "read-only bot".to_owned(),
                })
            }
            _ => None,
        });
        let c = ctx(&env, &gate);
        let err = execute_builtin_tool(
            &c,
            BUILTIN_FS_EDIT,
            json!({ "path": "src/lib.rs", "target": "fn", "replacement": "pub fn" }),
        )
        .await
        .err()
        .context("denied edit ran")?;
        assert!(matches!(&err, HarnessError::PolicyDenied(r) if r == "read-only bot"));
        assert!(
            !std::fs::read_to_string(env.workspace.path().join("src/lib.rs"))?.contains("pub fn")
        );

        // `exec` is also checked as an `ExecSpawn` with the binary and the resolved cwd; an
        // approval prompt counts as a denial here.
        let gate = RecordingGate::new(|a| match a {
            PolicyAction::ExecSpawn { .. } => Some(PolicyDecision::RequireUserApproval {
                prompt: "run sh?".to_owned(),
            }),
            _ => None,
        });
        let c = ctx(&env, &gate);
        let err = execute_builtin_tool(
            &c,
            BUILTIN_EXEC,
            json!({ "program": "sh", "args": ["-c", "touch ran"], "cwd": "src" }),
        )
        .await
        .err()
        .context("exec ran without approval")?;
        assert!(
            matches!(&err, HarnessError::PolicyDenied(r) if r.contains("user approval required: run sh?"))
        );
        assert!(!env.workspace.path().join("src/ran").exists());
        let seen = gate.seen.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let src = std::fs::canonicalize(env.workspace.path().join("src"))?;
        assert_eq!(
            seen,
            vec![
                PolicyAction::ToolCall {
                    tool_name: BUILTIN_EXEC.to_owned()
                },
                PolicyAction::ExecSpawn {
                    binary: "sh".to_owned(),
                    cwd: src,
                },
            ]
        );

        let err = execute_builtin_tool(&c, "rm_rf", json!({}))
            .await
            .err()
            .context("unknown built-in ran")?;
        assert!(err.to_string().contains("unknown built-in tool `rm_rf`"));
        Ok(())
    }

    #[test]
    fn definitions_cover_exactly_the_builtin_names() {
        let defs = builtin_tool_definitions();
        let names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                BUILTIN_FS_READ,
                BUILTIN_FS_EDIT,
                BUILTIN_GLOB,
                BUILTIN_GREP,
                BUILTIN_EXEC
            ]
        );
        for def in &defs {
            assert!(is_builtin_tool(&def.name));
            assert_eq!(def.input_schema["type"], "object", "{}", def.name);
            assert!(def.input_schema["required"].is_array(), "{}", def.name);
        }
        assert!(!is_builtin_tool("group_chat.post"));
    }
}
