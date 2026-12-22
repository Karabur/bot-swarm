//! Core MCP `browser.*` tool execution and secret-provider lifecycle wiring (`Plan 13`).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bs_browser::{BrowserAction, BrowserCaller, BrowserManager};
use bs_mcp::{
    CallToolResult, McpSessionPrincipal, TOOL_BROWSER_ACT, TOOL_BROWSER_CAPTURE_SESSION,
    TOOL_BROWSER_CLOSE_TAB, TOOL_BROWSER_CREATE_AND_FILL_LOGIN, TOOL_BROWSER_FILL_CREDENTIAL,
    TOOL_BROWSER_LIST_CREDENTIALS, TOOL_BROWSER_LIST_DOWNLOADS, TOOL_BROWSER_NAVIGATE,
    TOOL_BROWSER_OPEN, TOOL_BROWSER_REQUEST_TAKEOVER, TOOL_BROWSER_SAVE_DOWNLOAD,
    TOOL_BROWSER_SCREENSHOT, TOOL_BROWSER_SNAPSHOT, TOOL_BROWSER_TABS, TOOL_BROWSER_UPLOAD_FILE,
};
use bs_proto::{PolicyAction, PolicyDecision};
use bs_sandbox::canonicalize_best_effort;
use bs_storage::StorageDb;
use bs_vault::{
    BrowserSecretProviderRegistry, OnePasswordConfig, OnePasswordProvider, SecretScrubber,
    SecretStore, BUILTIN_BROWSER_PROVIDER_ID, ONEPASSWORD_PROVIDER_KIND,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::mcp_backend::{fail, json_result, parse_args};
use crate::runtime::RuntimeShared;

/// How long `browser.request_takeover` waits before returning `"pending"` to the Bot.
const TAKEOVER_WAIT_BUDGET: Duration = Duration::from_secs(120);

/// Re-registers persisted external browser secret providers (such as 1Password) from `state.db`.
pub(crate) async fn load_configured_providers(
    db: &StorageDb,
    store: &Arc<dyn SecretStore>,
    registry: &BrowserSecretProviderRegistry,
) {
    let rows = match db.browser().list_providers().await {
        Ok(rows) => rows,
        Err(err) => {
            tracing::warn!(error = %err, "could not load browser secret providers");
            return;
        }
    };
    for row in rows {
        if !row.enabled || row.kind != ONEPASSWORD_PROVIDER_KIND {
            continue;
        }
        let mut cfg: OnePasswordConfig = serde_json::from_str(&row.config_json).unwrap_or_default();
        cfg.provider_id = row.provider_id.clone();
        cfg.display_name = row.display_name.clone();
        cfg.read_only = row.read_only;
        match OnePasswordProvider::new(Arc::clone(store), cfg) {
            Ok(provider) => registry.register(Arc::new(provider)),
            Err(err) => {
                tracing::warn!(
                    provider_id = %row.provider_id,
                    error = %err,
                    "skipping invalid 1Password browser secret provider config"
                );
            }
        }
    }
}

/// Dispatches any reserved `browser.*` Core MCP tool call.
pub(crate) async fn handle_browser_tool(
    shared: &Arc<RuntimeShared>,
    principal: &McpSessionPrincipal,
    tool_name: &str,
    arguments: Value,
) -> std::result::Result<CallToolResult, CallToolResult> {
    let browser = shared.browser.clone().ok_or_else(|| {
        fail("sandboxed browser is not initialized on this node (no secret store)")
    })?;
    let caller = build_browser_caller(shared, principal).await?;

    let result = match tool_name {
        TOOL_BROWSER_OPEN => tool_open(shared, &browser, principal, &caller, arguments).await,
        TOOL_BROWSER_NAVIGATE => {
            tool_navigate(shared, &browser, principal, &caller, arguments).await
        }
        TOOL_BROWSER_SNAPSHOT => tool_snapshot(&browser, &caller, arguments).await,
        TOOL_BROWSER_SCREENSHOT => tool_screenshot(shared, &browser, principal, &caller, arguments).await,
        TOOL_BROWSER_ACT => tool_act(&browser, &caller, arguments).await,
        TOOL_BROWSER_TABS => {
            let tabs = browser.list_tabs(&caller).await.map_err(fail)?;
            json_result(&json!({ "tabs": tabs }))
        }
        TOOL_BROWSER_CLOSE_TAB => tool_close_tab(&browser, &caller, arguments).await,
        TOOL_BROWSER_UPLOAD_FILE => {
            tool_upload_file(shared, &browser, principal, &caller, arguments).await
        }
        TOOL_BROWSER_LIST_DOWNLOADS => tool_list_downloads(&browser, &caller, arguments).await,
        TOOL_BROWSER_SAVE_DOWNLOAD => {
            tool_save_download(shared, &browser, principal, &caller, arguments).await
        }
        TOOL_BROWSER_LIST_CREDENTIALS => tool_list_credentials(&browser, &caller, arguments).await,
        TOOL_BROWSER_FILL_CREDENTIAL => {
            tool_fill_credential(shared, &browser, principal, &caller, arguments).await
        }
        TOOL_BROWSER_CREATE_AND_FILL_LOGIN => {
            tool_create_and_fill_login(shared, &browser, principal, &caller, arguments).await
        }
        TOOL_BROWSER_CAPTURE_SESSION => tool_capture_session(&browser, &caller, arguments).await,
        TOOL_BROWSER_REQUEST_TAKEOVER => {
            tool_request_takeover(shared, &browser, principal, &caller, arguments).await
        }
        other => Err(fail(format!("unknown browser tool `{other}`"))),
    };

    // Always scrub tool outputs through the active vault SecretScrubber.
    let scrubber = (shared.scrubber)();
    match result {
        Ok(res) => Ok(scrub_result(res, &scrubber)),
        Err(err) => Err(scrub_result(err, &scrubber)),
    }
}

async fn build_browser_caller(
    shared: &Arc<RuntimeShared>,
    principal: &McpSessionPrincipal,
) -> std::result::Result<BrowserCaller, CallToolResult> {
    let settings = crate::access::load_settings(&shared.db).await;
    let grants = crate::access::session_grants(
        &shared.db,
        &principal.session_id,
        principal.bot_id.as_ref(),
        principal.project_id.as_ref(),
    )
    .await
    .map_err(fail)?;

    let mut granted_local_endpoints = BTreeSet::new();
    for (host, port) in grants.hosts() {
        let lower = host.to_ascii_lowercase();
        if let Some(p) = port {
            granted_local_endpoints.insert(format!("{lower}:{p}"));
            if lower == "localhost" {
                granted_local_endpoints.insert(format!("127.0.0.1:{p}"));
            }
        }
    }

    let mut denied_paths = Vec::new();
    if let Some(home) = &shared.config.user_home {
        denied_paths.extend(bs_sandbox::SandboxSpec::default_denied_paths(
            home,
            &shared.config.bot_swarm_home,
        ));
    }
    if let Ok(user_denies) = shared.db.sandbox_policy().list_denies().await {
        for rec in user_denies {
            denied_paths.push(PathBuf::from(rec.path));
        }
    }

    Ok(BrowserCaller {
        session_id: principal.session_id.as_str().to_owned(),
        bot_id: principal.bot_id.as_ref().map(|b| b.as_str().to_owned()),
        project_id: principal.project_id.as_ref().map(|p| p.as_str().to_owned()),
        denied_paths,
        granted_local_endpoints,
        egress_allowlist: settings.egress_allowlist,
    })
}

fn check_policy(
    shared: &RuntimeShared,
    principal: &McpSessionPrincipal,
    action: PolicyAction,
) -> std::result::Result<(), CallToolResult> {
    match shared
        .policy_gate
        .check(&principal.to_policy_context(), &action)
    {
        PolicyDecision::Allow => Ok(()),
        PolicyDecision::Deny { reason } => Err(fail(format!("policy denied: {reason}"))),
        PolicyDecision::RequireUserApproval { prompt } => {
            Err(fail(format!("user approval required: {prompt}")))
        }
    }
}

#[derive(Deserialize)]
struct OpenArgs {
    #[serde(default)]
    url: Option<String>,
}

async fn tool_open(
    shared: &RuntimeShared,
    browser: &BrowserManager,
    principal: &McpSessionPrincipal,
    caller: &BrowserCaller,
    arguments: Value,
) -> std::result::Result<CallToolResult, CallToolResult> {
    let args: OpenArgs = parse_args(arguments)?;
    if let Some(url) = &args.url {
        check_policy(
            shared,
            principal,
            PolicyAction::BrowserNavigate {
                profile_id: caller
                    .bot_id
                    .clone()
                    .unwrap_or_else(|| caller.session_id.clone()),
                url: url.clone(),
            },
        )?;
    }
    let summary = browser
        .open_tab(caller, args.url.as_deref())
        .await
        .map_err(fail)?;
    json_result(&serde_json::to_value(summary).map_err(fail)?)
}

#[derive(Deserialize)]
struct NavigateArgs {
    tab_id: String,
    url: String,
}

async fn tool_navigate(
    shared: &RuntimeShared,
    browser: &BrowserManager,
    principal: &McpSessionPrincipal,
    caller: &BrowserCaller,
    arguments: Value,
) -> std::result::Result<CallToolResult, CallToolResult> {
    let args: NavigateArgs = parse_args(arguments)?;
    check_policy(
        shared,
        principal,
        PolicyAction::BrowserNavigate {
            profile_id: args.tab_id.clone(),
            url: args.url.clone(),
        },
    )?;
    let url = browser
        .navigate(caller, &args.tab_id, &args.url)
        .await
        .map_err(fail)?;
    json_result(&json!({ "tab_id": args.tab_id, "url": url }))
}

#[derive(Deserialize)]
struct TabIdArgs {
    tab_id: String,
}

async fn tool_snapshot(
    browser: &BrowserManager,
    caller: &BrowserCaller,
    arguments: Value,
) -> std::result::Result<CallToolResult, CallToolResult> {
    let args: TabIdArgs = parse_args(arguments)?;
    let snap = browser.snapshot(caller, &args.tab_id).await.map_err(fail)?;
    json_result(&serde_json::to_value(snap).map_err(fail)?)
}

async fn tool_screenshot(
    shared: &RuntimeShared,
    browser: &BrowserManager,
    principal: &McpSessionPrincipal,
    caller: &BrowserCaller,
    arguments: Value,
) -> std::result::Result<CallToolResult, CallToolResult> {
    let args: TabIdArgs = parse_args(arguments)?;
    let png = browser
        .screenshot(caller, &args.tab_id)
        .await
        .map_err(fail)?;
    let dir = shared
        .config
        .session_tmp_root
        .join(principal.session_id.as_str())
        .join("browser-screenshots");
    std::fs::create_dir_all(&dir).map_err(fail)?;
    let filename = format!(
        "shot_{}.png",
        ulid::Ulid::new().to_string().to_lowercase()
    );
    let path = dir.join(filename);
    std::fs::write(&path, &png).map_err(fail)?;
    json_result(&json!({
        "tab_id": args.tab_id,
        "path": path.to_string_lossy(),
        "bytes": png.len(),
        "mime_type": "image/png",
    }))
}

#[derive(Deserialize)]
struct ActArgs {
    tab_id: String,
    action: String,
    #[serde(default)]
    ref_id: Option<String>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    clear_first: bool,
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    delta_x: f64,
    #[serde(default)]
    delta_y: f64,
}

async fn tool_act(
    browser: &BrowserManager,
    caller: &BrowserCaller,
    arguments: Value,
) -> std::result::Result<CallToolResult, CallToolResult> {
    let args: ActArgs = parse_args(arguments)?;
    let action = match args.action.as_str() {
        "click" => BrowserAction::Click {
            ref_id: args
                .ref_id
                .ok_or_else(|| fail("`click` requires `ref_id`"))?,
        },
        "type" => BrowserAction::Type {
            ref_id: args
                .ref_id
                .ok_or_else(|| fail("`type` requires `ref_id`"))?,
            text: args.text.ok_or_else(|| fail("`type` requires `text`"))?,
            clear_first: args.clear_first,
        },
        "press" => BrowserAction::Press {
            key: args.key.ok_or_else(|| fail("`press` requires `key`"))?,
        },
        "scroll" => BrowserAction::Scroll {
            delta_x: args.delta_x,
            delta_y: args.delta_y,
        },
        "back" => BrowserAction::Back,
        "forward" => BrowserAction::Forward,
        "reload" => BrowserAction::Reload,
        other => return Err(fail(format!("unknown browser action `{other}`"))),
    };
    browser.act(caller, &args.tab_id, action).await.map_err(fail)?;
    json_result(&json!({ "ok": true, "tab_id": args.tab_id }))
}

async fn tool_close_tab(
    browser: &BrowserManager,
    caller: &BrowserCaller,
    arguments: Value,
) -> std::result::Result<CallToolResult, CallToolResult> {
    let args: TabIdArgs = parse_args(arguments)?;
    browser.close_tab(caller, &args.tab_id).await.map_err(fail)?;
    json_result(&json!({ "closed": true, "tab_id": args.tab_id }))
}

#[derive(Deserialize)]
struct UploadArgs {
    tab_id: String,
    ref_id: String,
    path: String,
}

async fn tool_upload_file(
    shared: &Arc<RuntimeShared>,
    browser: &BrowserManager,
    principal: &McpSessionPrincipal,
    caller: &BrowserCaller,
    arguments: Value,
) -> std::result::Result<CallToolResult, CallToolResult> {
    let args: UploadArgs = parse_args(arguments)?;
    let verified = resolve_verified_bot_path(shared, principal, caller, &args.path, false).await?;
    browser
        .upload_file(caller, &args.tab_id, &args.ref_id, &verified)
        .await
        .map_err(fail)?;
    json_result(&json!({ "uploaded": true, "tab_id": args.tab_id }))
}

async fn tool_list_downloads(
    browser: &BrowserManager,
    caller: &BrowserCaller,
    arguments: Value,
) -> std::result::Result<CallToolResult, CallToolResult> {
    let args: TabIdArgs = parse_args(arguments)?;
    let files = browser
        .list_downloads(caller, &args.tab_id)
        .await
        .map_err(fail)?;
    json_result(&json!({ "tab_id": args.tab_id, "downloads": files }))
}

#[derive(Deserialize)]
struct SaveDownloadArgs {
    tab_id: String,
    download_name: String,
    dest_path: String,
}

async fn tool_save_download(
    shared: &Arc<RuntimeShared>,
    browser: &BrowserManager,
    principal: &McpSessionPrincipal,
    caller: &BrowserCaller,
    arguments: Value,
) -> std::result::Result<CallToolResult, CallToolResult> {
    let args: SaveDownloadArgs = parse_args(arguments)?;
    let verified =
        resolve_verified_bot_path(shared, principal, caller, &args.dest_path, true).await?;
    let bytes = browser
        .save_download(caller, &args.tab_id, &args.download_name, &verified)
        .await
        .map_err(fail)?;
    json_result(&json!({
        "saved": true,
        "path": verified.to_string_lossy(),
        "bytes": bytes,
    }))
}

#[derive(Deserialize)]
struct ListCredsArgs {
    #[serde(default)]
    tab_id: Option<String>,
}

async fn tool_list_credentials(
    browser: &BrowserManager,
    caller: &BrowserCaller,
    arguments: Value,
) -> std::result::Result<CallToolResult, CallToolResult> {
    let args: ListCredsArgs = parse_args(arguments)?;
    let url = if let Some(tid) = &args.tab_id {
        browser
            .list_tabs(caller)
            .await
            .map_err(fail)?
            .into_iter()
            .find(|t| t.tab_id == *tid)
            .map(|t| t.url)
            .unwrap_or_default()
    } else {
        String::new()
    };
    let creds = browser
        .list_credentials_for_url(caller, &url)
        .await
        .map_err(fail)?;
    json_result(&json!({ "credentials": creds }))
}

#[derive(Deserialize)]
struct FillCredArgs {
    tab_id: String,
    secret_id: String,
    #[serde(default)]
    username_ref: Option<String>,
    #[serde(default)]
    password_ref: Option<String>,
    #[serde(default)]
    totp_ref: Option<String>,
    #[serde(default)]
    submit: bool,
}

async fn tool_fill_credential(
    shared: &RuntimeShared,
    browser: &BrowserManager,
    principal: &McpSessionPrincipal,
    caller: &BrowserCaller,
    arguments: Value,
) -> std::result::Result<CallToolResult, CallToolResult> {
    let args: FillCredArgs = parse_args(arguments)?;
    check_policy(
        shared,
        principal,
        PolicyAction::BrowserFillSecret {
            secret_id: args.secret_id.clone(),
            provider_id: "policy".to_owned(),
            origin: args.tab_id.clone(),
        },
    )?;
    let _scrub = browser
        .fill_credential(
            caller,
            &args.tab_id,
            &args.secret_id,
            args.username_ref.as_deref(),
            args.password_ref.as_deref(),
            args.totp_ref.as_deref(),
            args.submit,
        )
        .await
        .map_err(fail)?;
    json_result(&json!({
        "filled": true,
        "tab_id": args.tab_id,
        "secret_id": args.secret_id,
        "submitted": args.submit,
    }))
}

#[derive(Deserialize)]
struct CreateLoginArgs {
    tab_id: String,
    #[serde(default = "default_builtin_provider")]
    provider_id: String,
    label: String,
    username: String,
    #[serde(default)]
    username_ref: Option<String>,
    password_ref: String,
    #[serde(default)]
    confirm_password_ref: Option<String>,
}

fn default_builtin_provider() -> String {
    BUILTIN_BROWSER_PROVIDER_ID.to_owned()
}

async fn tool_create_and_fill_login(
    shared: &RuntimeShared,
    browser: &BrowserManager,
    principal: &McpSessionPrincipal,
    caller: &BrowserCaller,
    arguments: Value,
) -> std::result::Result<CallToolResult, CallToolResult> {
    let args: CreateLoginArgs = parse_args(arguments)?;
    check_policy(
        shared,
        principal,
        PolicyAction::BrowserFillSecret {
            secret_id: args.label.clone(),
            provider_id: args.provider_id.clone(),
            origin: args.tab_id.clone(),
        },
    )?;
    let (meta, _scrub) = browser
        .create_and_fill_login(
            caller,
            &args.tab_id,
            &args.provider_id,
            &args.label,
            &args.username,
            args.username_ref.as_deref(),
            &args.password_ref,
            args.confirm_password_ref.as_deref(),
        )
        .await
        .map_err(fail)?;
    json_result(&json!({
        "created_and_filled": true,
        "credential": meta,
    }))
}

#[derive(Deserialize)]
struct CaptureSessionArgs {
    tab_id: String,
    label: String,
}

async fn tool_capture_session(
    browser: &BrowserManager,
    caller: &BrowserCaller,
    arguments: Value,
) -> std::result::Result<CallToolResult, CallToolResult> {
    let args: CaptureSessionArgs = parse_args(arguments)?;
    let meta = browser
        .capture_session(caller, &args.tab_id, &args.label)
        .await
        .map_err(fail)?;
    json_result(&json!({
        "captured": true,
        "session": meta,
    }))
}

#[derive(Deserialize)]
struct TakeoverArgs {
    tab_id: String,
    reason: String,
}

async fn tool_request_takeover(
    shared: &RuntimeShared,
    browser: &BrowserManager,
    principal: &McpSessionPrincipal,
    caller: &BrowserCaller,
    arguments: Value,
) -> std::result::Result<CallToolResult, CallToolResult> {
    let args: TakeoverArgs = parse_args(arguments)?;
    check_policy(
        shared,
        principal,
        PolicyAction::BrowserTakeoverRequest {
            profile_id: args.tab_id.clone(),
            reason: args.reason.clone(),
        },
    )?;
    let (record, rx) = browser
        .request_takeover(caller, &args.tab_id, &args.reason)
        .await
        .map_err(fail)?;

    match tokio::time::timeout(TAKEOVER_WAIT_BUDGET, rx).await {
        Ok(Ok(resolution)) => json_result(&serde_json::to_value(resolution).map_err(fail)?),
        Ok(Err(_)) => json_result(&json!({
            "request_id": record.request_id,
            "status": "cancelled",
        })),
        Err(_) => json_result(&json!({
            "request_id": record.request_id,
            "status": "pending",
            "message": "The user has not taken control yet. The request waits in this chat's approval panel.",
        })),
    }
}

/// Validates that `raw_path` lies within the Bot's own authorized workspace, session temp dir,
/// or granted folders, and NEVER overlaps any denied or write-denied path.
async fn resolve_verified_bot_path(
    shared: &Arc<RuntimeShared>,
    principal: &McpSessionPrincipal,
    caller: &BrowserCaller,
    raw_path: &str,
    write: bool,
) -> std::result::Result<PathBuf, CallToolResult> {
    let session_tmp = shared
        .config
        .session_tmp_root
        .join(principal.session_id.as_str());
    let default_root = shared.config.bot_swarm_home.join("workdir");
    let workspace_root = match &principal.project_id {
        Some(pid) => crate::executor::project_repo_root(shared, pid)
            .await
            .unwrap_or(default_root),
        None => default_root,
    };

    let candidate = {
        let p = Path::new(raw_path.trim());
        if p.as_os_str().is_empty() {
            return Err(fail("file path cannot be empty"));
        }
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            workspace_root.join(p)
        }
    };
    let canonical = canonicalize_best_effort(&candidate);

    // Deny list always wins.
    for denied in &caller.denied_paths {
        let d = canonicalize_best_effort(denied);
        if canonical == d || canonical.starts_with(&d) {
            return Err(fail(format!(
                "path `{}` is blocked by the sandbox deny list",
                canonical.display()
            )));
        }
    }
    // Never allow writing protected repo files.
    if write {
        let text = canonical.to_string_lossy();
        if text.contains("/.git/hooks/")
            || text.ends_with("/.git/hooks")
            || text.ends_with("/.bot-swarm/project.toml")
        {
            return Err(fail(format!(
                "path `{}` is write-protected",
                canonical.display()
            )));
        }
    }

    // Must lie inside workspace_root, session_tmp, or an applied path grant.
    let mut allowed_roots = vec![
        canonicalize_best_effort(&workspace_root),
        canonicalize_best_effort(&session_tmp),
    ];
    if let Some(grants) = shared
        .applied_path_grants
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&principal.session_id)
    {
        for (grant_path, grant_write) in grants {
            if !write || *grant_write {
                allowed_roots.push(canonicalize_best_effort(grant_path));
            }
        }
    }
    if !allowed_roots
        .iter()
        .any(|root| canonical == *root || canonical.starts_with(root))
    {
        return Err(fail(format!(
            "path `{}` is outside this Bot's authorized workspace",
            canonical.display()
        )));
    }
    Ok(canonical)
}

fn scrub_result(mut res: CallToolResult, scrubber: &SecretScrubber) -> CallToolResult {
    for item in &mut res.content {
        match item {
            bs_mcp::McpContent::Text { text } => *text = scrubber.scrub_str(text),
        }
    }
    res
}
