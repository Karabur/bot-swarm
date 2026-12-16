//! Per-plugin isolated QuickJS runtime (`T5.1`, `FR-U13`, `NFR-U2`).
//!
//! Enforces a 32 MB memory cap and 5,000 ms execution wall-time budget per invocation,
//! exposes scoped `bs_kv_{get,set,delete}` backed by `PackagesRepo`, enforces
//! `manifest.permissions.net` on `bs_fetch` routed through `VaultHttpClient`, lets a tool call
//! lease the Bot secrets in `manifest.permissions.secrets` (`bs.secrets.lease`), runs real
//! timers (`setTimeout`, `setInterval`) inside the budget, and provides
//! `run_package_verification` for staging verification.
//!
//! **Event loop.** A script or tool handler may return a Promise. The runtime then runs the
//! QuickJS job queue and the timers until that Promise settles, inside the same time budget.
//! When the result is ready, the call ends: timers still pending are dropped and every secret
//! lease of the call is revoked.

use crate::error::{PluginError, Result};
use crate::manifest::ExtensionManifest;
use crate::registry::{
    CatalogItem, CatalogSpec, ExtensionRegistry, LaunchParamField, PluginAgentToolSpec,
};
use crate::ts_strip::strip_typescript;
use bs_mcp::{CallToolResult, McpSessionPrincipal};
use bs_proto::SessionId;
use bs_storage::{PluginKvQuota, PluginKvRecord, StorageDb};
use bs_vault::{OutgoingHttpRequest, VaultHttpClient};
use chrono::Utc;
use reqwest::Method;
use rquickjs::promise::PromiseState;
use rquickjs::{
    CatchResultExt, Context, Ctx, Exception, Function, Module, Persistent, Runtime, Value,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Default per-plugin QuickJS heap limit (32 MB).
pub const DEFAULT_MEMORY_LIMIT_BYTES: usize = 32 * 1024 * 1024;

/// Default per-invocation execution timeout (5,000 ms).
pub const DEFAULT_EXECUTION_BUDGET_MS: u64 = 5_000;

/// Most timers one call may have pending at once.
pub const MAX_PENDING_TIMERS: usize = 1_000;

/// Most calls of one plugin that run at once (each has its own QuickJS heap and blocking
/// thread). Further calls wait for a free slot, at most one execution budget long.
pub const MAX_CONCURRENT_PLUGIN_CALLS: usize = 4;

/// Largest response body one `bs.fetch` reads (4 MiB). It is read as a stream, and a longer
/// body fails the fetch instead of being buffered on the Rust side.
pub const MAX_FETCH_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

/// Most response bytes all `bs.fetch` calls of one plugin call may read together (16 MiB).
pub const MAX_FETCH_BYTES_PER_CALL: usize = 16 * 1024 * 1024;

/// What [`PluginSecretLeaser::lease`] returns: the placeholder, or why the secret is not
/// available.
pub type SecretLeaseFuture<'a> =
    Pin<Box<dyn Future<Output = std::result::Result<String, String>> + Send + 'a>>;

/// Mints the Bot secret leases of `bs.secrets.lease` (the runtime implements it: it owns the
/// lease manager, the secret records and the policy gate).
///
/// The QuickJS runtime calls it only during a tool call and only for a secret that
/// `manifest.permissions.secrets` lists. It revokes each lease when the call ends.
pub trait PluginSecretLeaser: Send + Sync {
    /// Mints a lease of the Bot secret `secret_name` for plugin `plugin_id`, bound to the
    /// session of `caller`, with the secret's stored sink policy. Returns the placeholder
    /// `{{BS_SECRET:…}}` (never the value).
    fn lease<'a>(
        &'a self,
        plugin_id: &'a str,
        caller: &'a McpSessionPrincipal,
        secret_name: &'a str,
    ) -> SecretLeaseFuture<'a>;

    /// Revokes a lease that [`Self::lease`] minted.
    fn revoke(&self, placeholder: &str);
}

/// Host dependencies injected into a plugin's QuickJS sandbox.
#[derive(Clone)]
pub struct PluginHostDeps {
    pub db: StorageDb,
    /// HTTP client for `bs.fetch`. It resolves `{{BS_SECRET:…}}` placeholders leased to
    /// `session_id` and scrubs errors. `None`: `bs.fetch` fails (no network on this node).
    pub vault_http: Option<Arc<VaultHttpClient>>,
    /// Session that `bs.fetch` runs for while the plugin loads. A tool call runs for the
    /// calling agent session instead, so the plugin can use only that session's leases.
    pub session_id: SessionId,
    pub registry: Option<ExtensionRegistry>,
    /// Mints the leases of `bs.secrets.lease`. `None`: the call throws.
    pub secrets: Option<Arc<dyn PluginSecretLeaser>>,
    /// The agent session of the running tool call (set by the runtime for each call).
    /// `bs.secrets.lease` works only when it is set.
    pub caller: Option<McpSessionPrincipal>,
}

/// What a plugin registered when [`PluginRuntime::load`] ran its entry file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PluginLoadReport {
    /// Registered MCP tool names (namespaced `<plugin_id>.<name>`).
    pub tools: Vec<String>,
    /// Registered catalog identifiers.
    pub catalogs: Vec<String>,
}

/// Prefix of the MCP tool names of plugin `plugin_id`.
pub fn plugin_tool_prefix(plugin_id: &str) -> String {
    format!("{plugin_id}.")
}

/// MCP name of the tool `name` that plugin `plugin_id` registered: `<plugin_id>.<name>`
/// (unchanged when the plugin already used that prefix).
pub fn namespaced_tool_name(plugin_id: &str, name: &str) -> String {
    let prefix = plugin_tool_prefix(plugin_id);
    if name.starts_with(&prefix) {
        name.to_owned()
    } else {
        format!("{prefix}{name}")
    }
}

/// The entry file of a logic plugin package: `entry` from the manifest, else the first of
/// `plugin.ts`, `plugin.js`, `index.ts`, `index.js` that exists.
pub fn plugin_entry_file(pkg_dir: &Path, manifest: &ExtensionManifest) -> Option<String> {
    let mut candidates: Vec<String> = Vec::new();
    if let Some(entry) = &manifest.entry {
        if entry.ends_with(".ts") || entry.ends_with(".js") || entry.ends_with(".mjs") {
            candidates.push(entry.clone());
        }
    }
    for default_entry in ["plugin.ts", "plugin.js", "index.ts", "index.js"] {
        candidates.push(default_entry.to_owned());
    }
    candidates
        .into_iter()
        .find(|rel| pkg_dir.join(rel).is_file())
}

/// Configuration for a [`PluginRuntime`].
#[derive(Debug, Clone)]
pub struct PluginRuntimeConfig {
    pub memory_limit_bytes: usize,
    pub execution_budget: Duration,
}

impl Default for PluginRuntimeConfig {
    fn default() -> Self {
        Self {
            memory_limit_bytes: DEFAULT_MEMORY_LIMIT_BYTES,
            execution_budget: Duration::from_millis(DEFAULT_EXECUTION_BUDGET_MS),
        }
    }
}

/// Result returned by [`run_package_verification`].
#[derive(Debug, Clone, PartialEq)]
pub struct PackageVerificationResult {
    pub manifest: ExtensionManifest,
    pub files_checked: Vec<String>,
    pub ran_tests: bool,
}

#[derive(Debug, Deserialize)]
struct JsFetchInit {
    #[serde(default)]
    method: Option<String>,
    #[serde(default)]
    headers: HashMap<String, String>,
    #[serde(default)]
    body: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct JsFetchResponse {
    status: u16,
    ok: bool,
    headers: HashMap<String, String>,
    body_text: String,
}

#[derive(Debug, Clone, Deserialize)]
struct JsToolReg {
    tool_name: String,
    description: String,
    input_schema: serde_json::Value,
}

#[derive(Debug, Clone, Deserialize)]
struct JsCatalogReg {
    catalog_id: String,
    title: String,
    #[serde(default)]
    icon: Option<String>,
    #[serde(default)]
    launch_schema: Vec<LaunchParamField>,
}

const WINTERCG_SHIM_JS: &str = r#"
(function(global) {
    if (!global.console) { global.console = {}; }
    const fmt = (args) => args.map((a) => {
        if (typeof a === "string") return a;
        try { return JSON.stringify(a); } catch (_) { return String(a); }
    }).join(" ");
    global.console.log = (...args) => __bs_console_raw("info", fmt(args));
    global.console.warn = (...args) => __bs_console_raw("warn", fmt(args));
    global.console.error = (...args) => __bs_console_raw("error", fmt(args));

    global.bs_kv_get = function(key) {
        const raw = __bs_kv_get_raw(String(key));
        return (raw === null || raw === undefined) ? null : JSON.parse(raw);
    };
    global.bs_kv_set = function(key, val) {
        return __bs_kv_set_raw(String(key), JSON.stringify(val === undefined ? null : val));
    };
    global.bs_kv_delete = function(key) {
        return __bs_kv_delete_raw(String(key));
    };

    global.bs_fetch = function(url, init) {
        const opts = init ? JSON.stringify(init) : "{}";
        const res = JSON.parse(__bs_fetch_raw(String(url), opts));
        return {
            status: res.status,
            ok: res.ok,
            headers: res.headers || {},
            body: res.bodyText,
            text: function() { return res.bodyText; },
            json: function() { return JSON.parse(res.bodyText); }
        };
    };

    global.__bs_tool_handlers = global.__bs_tool_handlers || {};
    global.__bs_catalog_handlers = global.__bs_catalog_handlers || {};

    global.bs_register_tool = function(toolName, description, inputSchema, handlerFn) {
        global.__bs_tool_handlers[String(toolName)] = handlerFn;
        __bs_register_tool_raw(JSON.stringify({
            tool_name: String(toolName),
            description: String(description || ""),
            input_schema: inputSchema || { type: "object", properties: {} }
        }));
    };

    global.bs_register_catalog = function(spec, listFn) {
        const id = String(spec.catalog_id);
        global.__bs_catalog_handlers[id] = listFn;
        __bs_register_catalog_raw(JSON.stringify({
            catalog_id: id,
            title: String(spec.title || id),
            icon: spec.icon || null,
            launch_schema: spec.launch_schema || []
        }));
    };

    global.bs = {
        kv: {
            get: global.bs_kv_get,
            set: global.bs_kv_set,
            delete: global.bs_kv_delete,
        },
        fetch: global.bs_fetch,
        secrets: {
            // Returns a placeholder `{{BS_SECRET:…}}` for a secret in
            // `manifest.permissions.secrets`. Only `bs.fetch` can use it, only for the hosts
            // the secret allows, and only until the tool call ends.
            lease: function(name) { return __bs_secret_lease_raw(String(name)); },
        },
        registerTool: global.bs_register_tool,
        registerCatalog: global.bs_register_catalog,
    };

    if (typeof global.TextEncoder === "undefined") {
        global.TextEncoder = class TextEncoder {
            encode(str) {
                const utf8 = unescape(encodeURIComponent(String(str)));
                const arr = new Uint8Array(utf8.length);
                for (let i = 0; i < utf8.length; i++) arr[i] = utf8.charCodeAt(i);
                return arr;
            }
        };
    }
    if (typeof global.TextDecoder === "undefined") {
        global.TextDecoder = class TextDecoder {
            decode(bytes) {
                if (!bytes) return "";
                let bin = "";
                for (let i = 0; i < bytes.length; i++) bin += String.fromCharCode(bytes[i]);
                return decodeURIComponent(escape(bin));
            }
        };
    }
    if (typeof global.URL === "undefined") {
        global.URL = class URL {
            constructor(input) {
                const m = /^([a-zA-Z][a-zA-Z0-9+.-]*):\/\/([^\/:?#]+)(?::(\d+))?([^?#]*)(\?[^#]*)?(#.*)?$/.exec(String(input));
                if (!m) throw new TypeError("Invalid URL: " + input);
                this.href = String(input);
                this.protocol = m[1] + ":";
                this.hostname = m[2];
                this.port = m[3] || "";
                this.host = this.port ? (this.hostname + ":" + this.port) : this.hostname;
                this.pathname = m[4] || "/";
                this.search = m[5] || "";
                this.hash = m[6] || "";
            }
            toString() { return this.href; }
        };
    }
    if (typeof global.crypto === "undefined") { global.crypto = {}; }
    // From the host's OS random source, never `Math.random`: plugins use it for nonces and
    // idempotency keys.
    global.crypto.randomUUID = function() { return __bs_random_uuid(); };
    // Timers: the host keeps the due times, this map keeps the callbacks. The host calls
    // `__bs_timer_fire` from its event loop when a timer is due.
    const timerFns = new Map();
    const addTimer = (repeat) => function(fn, ms, ...args) {
        const id = __bs_timer_add(Number(ms) || 0, repeat);
        timerFns.set(id, { fn: fn, args: args });
        return id;
    };
    const clearTimer = function(id) {
        if (typeof id !== "number") return;
        timerFns.delete(id);
        __bs_timer_clear(id);
    };
    global.setTimeout = addTimer(false);
    global.setInterval = addTimer(true);
    global.clearTimeout = clearTimer;
    global.clearInterval = clearTimer;
    global.__bs_timer_fire = function(id, repeat) {
        const timer = timerFns.get(id);
        if (!timer) return;
        if (!repeat) timerFns.delete(id);
        // As in browsers, a string callback is not evaluated here.
        if (typeof timer.fn === "function") timer.fn(...timer.args);
    };
})(globalThis);
"#;

/// Isolated QuickJS sandbox bound to a single [`ExtensionManifest`].
#[derive(Clone)]
pub struct PluginRuntime {
    manifest: Arc<ExtensionManifest>,
    deps: Option<PluginHostDeps>,
    config: PluginRuntimeConfig,
    /// Call slots ([`MAX_CONCURRENT_PLUGIN_CALLS`]), shared by the clones of this runtime.
    call_slots: Arc<tokio::sync::Semaphore>,
}

impl PluginRuntime {
    /// Creates an isolated [`PluginRuntime`] with host KV, HTTP, and optional registry bindings.
    pub fn new(
        manifest: ExtensionManifest,
        deps: PluginHostDeps,
        config: PluginRuntimeConfig,
    ) -> Self {
        Self {
            manifest: Arc::new(manifest),
            deps: Some(deps),
            config,
            call_slots: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_PLUGIN_CALLS)),
        }
    }

    /// Creates a minimal syntax/test-only [`PluginRuntime`] without persistent host KV/HTTP.
    pub fn verification_only(manifest: ExtensionManifest, execution_budget: Duration) -> Self {
        Self {
            manifest: Arc::new(manifest),
            deps: None,
            config: PluginRuntimeConfig {
                memory_limit_bytes: DEFAULT_MEMORY_LIMIT_BYTES,
                execution_budget,
            },
            call_slots: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_PLUGIN_CALLS)),
        }
    }

    /// Waits for a free call slot, at most one execution budget long. The permit is held
    /// until the QuickJS thread of the call has finished.
    async fn acquire_call_slot(&self) -> Result<tokio::sync::OwnedSemaphorePermit> {
        let acquire = Arc::clone(&self.call_slots).acquire_owned();
        match tokio::time::timeout(self.config.execution_budget, acquire).await {
            Ok(Ok(permit)) => Ok(permit),
            Ok(Err(_)) => Err(PluginError::QuickJs(
                "plugin call slots are closed".to_owned(),
            )),
            Err(_) => Err(PluginError::TooManyCalls {
                limit: MAX_CONCURRENT_PLUGIN_CALLS,
            }),
        }
    }

    /// Evaluates a TypeScript or JavaScript source string inside the isolated QuickJS sandbox.
    pub async fn eval_ts(&self, filename: &str, source: &str) -> Result<serde_json::Value> {
        let stripped = if filename.ends_with(".ts") || filename.ends_with(".tsx") {
            strip_typescript(source)?
        } else {
            source.to_owned()
        };
        self.eval_js(filename, &stripped).await
    }

    /// Runs a TypeScript or JavaScript source, then the JavaScript expression `call` after it,
    /// in the same scope, and returns the value of `call` (awaited when it is a Promise).
    ///
    /// Works for a script and for an ES module: in a module, `call` sees the module's own
    /// top-level declarations.
    pub async fn eval_ts_with_call(
        &self,
        filename: &str,
        source: &str,
        call: &str,
    ) -> Result<serde_json::Value> {
        let stripped = if filename.ends_with(".ts") || filename.ends_with(".tsx") {
            strip_typescript(source)?
        } else {
            source.to_owned()
        };
        self.run_source(filename, &stripped, Some(call)).await
    }

    /// Evaluates already-stripped JavaScript inside an isolated QuickJS runtime with
    /// memory and CPU wall-time limits enforced.
    ///
    /// The result is the completion value of a script, or the `default` export of an ES module
    /// (both awaited when they are a Promise).
    pub async fn eval_js(&self, filename: &str, js_source: &str) -> Result<serde_json::Value> {
        self.run_source(filename, js_source, None).await
    }

    async fn run_source(
        &self,
        filename: &str,
        js_source: &str,
        call: Option<&str>,
    ) -> Result<serde_json::Value> {
        let handle = tokio::runtime::Handle::current();
        let manifest = Arc::clone(&self.manifest);
        let deps = self.deps.clone();
        let config = self.config.clone();
        let code = js_source.to_owned();
        let call = call.map(str::to_owned);
        let fname = filename.to_owned();

        let slot = self.acquire_call_slot().await?;
        let (result, pending_tools, pending_catalogs) = tokio::task::spawn_blocking(move || {
            let _slot = slot;
            execute_in_qjs(
                &manifest,
                deps.as_ref(),
                &config,
                &fname,
                &code,
                call.as_deref(),
                &handle,
            )
        })
        .await
        .map_err(|err| PluginError::QuickJs(format!("sandbox thread panicked: {err}")))??;

        if let Some(reg) = self.deps.as_ref().and_then(|d| d.registry.as_ref()) {
            let source: Arc<str> = Arc::from(js_source);
            self.commit_registrations(reg, &source, pending_tools, pending_catalogs)?;
        }

        Ok(result)
    }

    /// Loads the plugin: runs its entry source (TypeScript is stripped) once, then replaces
    /// every tool and catalog this plugin had in the registry with the ones it registered
    /// now, in one step. Tool names are namespaced `<plugin_id>.<name>`.
    ///
    /// When the source fails (syntax error, exception, time or memory budget) or the registry
    /// refuses the new registrations, the registry keeps the previous registrations and the
    /// error is returned. Each handler runs the source it was registered with, so the old
    /// handlers keep running the old source.
    pub async fn load(&self, filename: &str, source: &str) -> Result<PluginLoadReport> {
        let js_source = if filename.ends_with(".ts") || filename.ends_with(".tsx") {
            strip_typescript(source)?
        } else {
            source.to_owned()
        };
        let handle = tokio::runtime::Handle::current();
        let manifest = Arc::clone(&self.manifest);
        let deps = self.deps.clone();
        let config = self.config.clone();
        let code = js_source.clone();
        let fname = filename.to_owned();
        let slot = self.acquire_call_slot().await?;
        let (_, pending_tools, pending_catalogs) = tokio::task::spawn_blocking(move || {
            let _slot = slot;
            execute_in_qjs(
                &manifest,
                deps.as_ref(),
                &config,
                &fname,
                &code,
                None,
                &handle,
            )
        })
        .await
        .map_err(|err| PluginError::QuickJs(format!("sandbox thread panicked: {err}")))??;

        // The new handlers carry the new source; the old ones keep theirs. Nothing is
        // published until the registry accepts the whole set.
        let plugin_id = self.manifest.id.clone();
        let source: Arc<str> = Arc::from(js_source);
        let (tools, catalogs) = self.build_specs(&source, pending_tools, pending_catalogs, true);
        let report = PluginLoadReport {
            tools: tools.iter().map(|t| t.tool_name.clone()).collect(),
            catalogs: catalogs.iter().map(|c| c.catalog_id.clone()).collect(),
        };
        if let Some(registry) = self.deps.as_ref().and_then(|d| d.registry.as_ref()) {
            registry.replace_plugin(&plugin_id, tools, catalogs)?;
        }
        Ok(report)
    }

    /// The manifest this runtime was built for.
    pub fn manifest(&self) -> &ExtensionManifest {
        &self.manifest
    }

    /// Builds registry entries whose handlers run `source` (the source that registered them).
    fn build_specs(
        &self,
        source: &Arc<str>,
        tools: Vec<JsToolReg>,
        catalogs: Vec<JsCatalogReg>,
        namespaced: bool,
    ) -> (Vec<PluginAgentToolSpec>, Vec<CatalogSpec>) {
        let plugin_id = self.manifest.id.clone();
        let tool_specs = tools
            .into_iter()
            .map(|tool| {
                let runtime = self.clone();
                let source = Arc::clone(source);
                let handler_name = tool.tool_name.clone();
                let tool_name = if namespaced {
                    namespaced_tool_name(&plugin_id, &tool.tool_name)
                } else {
                    tool.tool_name
                };
                PluginAgentToolSpec {
                    tool_name,
                    plugin_id: plugin_id.clone(),
                    description: tool.description,
                    input_schema: tool.input_schema,
                    handler: Arc::new(move |principal: bs_mcp::McpSessionPrincipal, args| {
                        let rt = runtime.clone();
                        let source = Arc::clone(&source);
                        let tname = handler_name.clone();
                        Box::pin(async move {
                            let value = rt
                                .invoke_tool_handler(&source, &tname, args, Some(principal))
                                .await?;
                            CallToolResult::json(&value).map_err(PluginError::from)
                        })
                    }),
                }
            })
            .collect();
        let catalog_specs = catalogs
            .into_iter()
            .map(|cat| {
                let runtime = self.clone();
                let source = Arc::clone(source);
                let cat_id = cat.catalog_id.clone();
                CatalogSpec {
                    catalog_id: cat.catalog_id,
                    plugin_id: plugin_id.clone(),
                    title: cat.title,
                    icon: cat.icon,
                    launch_schema: cat.launch_schema,
                    list_items_fn: Arc::new(move || {
                        let rt = runtime.clone();
                        let source = Arc::clone(&source);
                        let cid = cat_id.clone();
                        Box::pin(async move { rt.invoke_catalog_handler(&source, &cid).await })
                    }),
                    agents: Some(self.manifest.permissions.agents.clone()),
                }
            })
            .collect();
        (tool_specs, catalog_specs)
    }

    fn commit_registrations(
        &self,
        registry: &ExtensionRegistry,
        source: &Arc<str>,
        tools: Vec<JsToolReg>,
        catalogs: Vec<JsCatalogReg>,
    ) -> Result<()> {
        let (tools, catalogs) = self.build_specs(source, tools, catalogs, false);
        for tool in tools {
            registry.register_tool(tool)?;
        }
        for cat in catalogs {
            registry.register_catalog(cat)?;
        }
        Ok(())
    }

    async fn invoke_tool_handler(
        &self,
        source: &Arc<str>,
        tool_name: &str,
        args: serde_json::Value,
        caller: Option<McpSessionPrincipal>,
    ) -> Result<serde_json::Value> {
        let base_source = Arc::clone(source);
        let args_json = serde_json::to_string(&args)?;
        let tool_name_json = serde_json::to_string(tool_name)?;
        let call = format!(
            "(function(){{ const fn = globalThis.__bs_tool_handlers[{tool_name_json}]; if (typeof fn !== 'function') throw new Error('missing tool handler'); return fn({args_json}); }})()"
        );
        let handle = tokio::runtime::Handle::current();
        let manifest = Arc::clone(&self.manifest);
        // `bs.fetch` resolves only the leases of the agent session that called the tool, and
        // `bs.secrets.lease` mints leases for that session only.
        let deps = self.deps.clone().map(|mut deps| {
            if let Some(caller) = caller {
                deps.session_id = caller.session_id.clone();
                deps.caller = Some(caller);
            }
            deps
        });
        let config = self.config.clone();

        let slot = self.acquire_call_slot().await?;
        let (val, _, _) = tokio::task::spawn_blocking(move || {
            let _slot = slot;
            execute_in_qjs(
                &manifest,
                deps.as_ref(),
                &config,
                "tool_call.js",
                &base_source,
                Some(&call),
                &handle,
            )
        })
        .await
        .map_err(|err| PluginError::QuickJs(format!("sandbox thread panicked: {err}")))??;
        Ok(val)
    }

    async fn invoke_catalog_handler(
        &self,
        source: &Arc<str>,
        catalog_id: &str,
    ) -> Result<Vec<CatalogItem>> {
        let base_source = Arc::clone(source);
        let cat_json = serde_json::to_string(catalog_id)?;
        let call = format!(
            "(function(){{ const fn = globalThis.__bs_catalog_handlers[{cat_json}]; if (typeof fn !== 'function') throw new Error('missing catalog handler'); return fn(); }})()"
        );
        let handle = tokio::runtime::Handle::current();
        let manifest = Arc::clone(&self.manifest);
        let deps = self.deps.clone();
        let config = self.config.clone();

        let slot = self.acquire_call_slot().await?;
        let (val, _, _) = tokio::task::spawn_blocking(move || {
            let _slot = slot;
            execute_in_qjs(
                &manifest,
                deps.as_ref(),
                &config,
                "catalog_list.js",
                &base_source,
                Some(&call),
                &handle,
            )
        })
        .await
        .map_err(|err| PluginError::QuickJs(format!("sandbox thread panicked: {err}")))??;
        let items: Vec<CatalogItem> = serde_json::from_value(val)?;
        Ok(items)
    }
}

/// The timers of one call: due times on the host side (the callbacks live in JS).
#[derive(Debug, Default)]
struct TimerQueue {
    next_id: u32,
    /// `id -> (due, interval)`; `interval` is `Some` for `setInterval`.
    timers: BTreeMap<u32, (Instant, Option<Duration>)>,
}

impl TimerQueue {
    /// Adds a timer that is due `delay_ms` from now. `None` when too many are pending.
    fn add(&mut self, delay_ms: f64, repeat: bool) -> Option<u32> {
        if self.timers.len() >= MAX_PENDING_TIMERS {
            return None;
        }
        // NaN, negative and huge delays behave as in browsers: 0, 0, and "never in budget".
        let ms = if delay_ms.is_finite() && delay_ms > 0.0 {
            delay_ms.min(f64::from(u32::MAX))
        } else {
            0.0
        };
        let delay = Duration::from_micros((ms * 1000.0) as u64);
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let id = self.next_id;
        // An interval of 0 would never let the loop sleep; use at least 1 ms.
        let interval = repeat.then(|| delay.max(Duration::from_millis(1)));
        self.timers.insert(id, (Instant::now() + delay, interval));
        Some(id)
    }

    fn clear(&mut self, id: u32) {
        self.timers.remove(&id);
    }

    /// The timer that is due first (the older one on a tie).
    fn next_due(&self) -> Option<(u32, Instant)> {
        self.timers
            .iter()
            .min_by_key(|(id, (due, _))| (*due, **id))
            .map(|(id, (due, _))| (*id, *due))
    }

    /// Takes timer `id` to run it now: a timeout is removed, an interval is due again one
    /// interval later. Returns whether it repeats, or `None` if it was cleared.
    fn take(&mut self, id: u32) -> Option<bool> {
        let (_, interval) = self.timers.get(&id).copied()?;
        match interval {
            Some(every) => {
                if let Some(timer) = self.timers.get_mut(&id) {
                    timer.0 = Instant::now() + every;
                }
                Some(true)
            }
            None => {
                self.timers.remove(&id);
                Some(false)
            }
        }
    }
}

/// The secret leases one call minted: `(secret name, placeholder)`.
type MintedLeases = Arc<Mutex<Vec<(String, String)>>>;

/// Revokes every lease of a call when the call ends (also on an error or a panic).
struct LeaseRevoker {
    leaser: Option<Arc<dyn PluginSecretLeaser>>,
    minted: MintedLeases,
}

impl Drop for LeaseRevoker {
    fn drop(&mut self) {
        let Some(leaser) = &self.leaser else {
            return;
        };
        let minted = std::mem::take(&mut *self.minted.lock().unwrap_or_else(|p| p.into_inner()));
        for (_, placeholder) in minted {
            leaser.revoke(&placeholder);
        }
    }
}

/// Replaces the placeholders of `minted` in a call result: they are revoked anyway, and the
/// agent has no use for them.
fn redact_placeholders(value: serde_json::Value, minted: &MintedLeases) -> serde_json::Value {
    let minted = minted.lock().unwrap_or_else(|p| p.into_inner());
    if minted.is_empty() {
        return value;
    }
    let Ok(mut text) = serde_json::to_string(&value) else {
        return value;
    };
    for (name, placeholder) in minted.iter() {
        text = text.replace(placeholder.as_str(), &format!("[lease of secret {name}]"));
    }
    serde_json::from_str(&text).unwrap_or(value)
}

fn execute_in_qjs(
    manifest: &ExtensionManifest,
    deps: Option<&PluginHostDeps>,
    config: &PluginRuntimeConfig,
    filename: &str,
    js_source: &str,
    call: Option<&str>,
    tokio_handle: &tokio::runtime::Handle,
) -> Result<(serde_json::Value, Vec<JsToolReg>, Vec<JsCatalogReg>)> {
    let minted: MintedLeases = Arc::default();
    // Declared first, so it is dropped last: after the JS runtime is gone.
    let _revoker = LeaseRevoker {
        leaser: deps.and_then(|d| d.secrets.clone()),
        minted: Arc::clone(&minted),
    };

    let rt = Runtime::new().map_err(|err| PluginError::QuickJs(err.to_string()))?;
    rt.set_memory_limit(config.memory_limit_bytes);
    rt.set_max_stack_size(512 * 1024);

    let deadline = Instant::now() + config.execution_budget;
    let timed_out = Arc::new(AtomicBool::new(false));
    let timed_out_flag = Arc::clone(&timed_out);
    rt.set_interrupt_handler(Some(Box::new(move || {
        if Instant::now() >= deadline {
            timed_out_flag.store(true, Ordering::Relaxed);
            true
        } else {
            false
        }
    })));

    let call_deadline = CallDeadline {
        at: deadline,
        timed_out: Arc::clone(&timed_out),
        handle: tokio_handle.clone(),
    };

    let ctx = Context::full(&rt).map_err(|err| PluginError::QuickJs(err.to_string()))?;
    let pending_tools: Arc<Mutex<Vec<JsToolReg>>> = Arc::new(Mutex::new(Vec::new()));
    let pending_catalogs: Arc<Mutex<Vec<JsCatalogReg>>> = Arc::new(Mutex::new(Vec::new()));
    let timers: Arc<Mutex<TimerQueue>> = Arc::default();
    let limits = ErrorLimits {
        timed_out: &timed_out,
        budget: config.execution_budget,
        memory_limit_bytes: config.memory_limit_bytes,
    };
    let is_module = is_es_module(js_source);
    // The caller's expression runs after the source, in the same scope. A script's result is
    // its completion value. A module has none: its result is an export, read after the module
    // has finished evaluating (the call's own export, else `default`).
    let source = match (call, is_module) {
        (None, _) => js_source.to_owned(),
        (Some(call), false) => format!("{js_source}\n;({call});"),
        (Some(call), true) => {
            format!("{js_source}\n;export const {MODULE_CALL_EXPORT} = ({call});")
        }
    };
    let module_result_export = if call.is_some() {
        MODULE_CALL_EXPORT
    } else {
        "default"
    };

    // Run the source and keep its completion value (for a module: its evaluation Promise, and
    // its namespace).
    type Completion = (
        Persistent<Value<'static>>,
        Option<Persistent<rquickjs::Object<'static>>>,
    );
    let completion: Result<Completion> = ctx.with(|ctx| {
        install_host_bindings(
            &ctx,
            manifest,
            deps,
            &HostState {
                pending_tools: &pending_tools,
                pending_catalogs: &pending_catalogs,
                timers: &timers,
                minted: &minted,
                deadline: &call_deadline,
            },
        )?;

        ctx.eval::<(), _>(WINTERCG_SHIM_JS)
            .catch(&ctx)
            .map_err(|err| PluginError::QuickJs(format!("bootstrap failed: {err}")))?;

        if is_module {
            let (module, promise) = Module::declare(ctx.clone(), filename, source)
                .catch(&ctx)
                .map_err(|err| limits.classify(err))?
                .eval()
                .catch(&ctx)
                .map_err(|err| limits.classify(err))?;
            let namespace = module
                .namespace()
                .catch(&ctx)
                .map_err(|err| limits.classify(err))?;
            Ok((
                Persistent::save(&ctx, promise.into_value()),
                Some(Persistent::save(&ctx, namespace)),
            ))
        } else {
            let value: Value<'_> = ctx
                .eval(source)
                .catch(&ctx)
                .map_err(|err| limits.classify(err))?;
            Ok((Persistent::save(&ctx, value), None))
        }
    });

    let result = completion.and_then(|(completion, namespace)| {
        let value = run_event_loop(&rt, &ctx, completion, &timers, deadline, &limits, config)?;
        let Some(namespace) = namespace else {
            return Ok(value);
        };
        let export = ctx.with(|ctx| -> Result<Persistent<Value<'static>>> {
            let value: Value<'_> = namespace
                .restore(&ctx)
                .and_then(|ns| ns.get(module_result_export))
                .catch(&ctx)
                .map_err(|err| limits.classify(err))?;
            Ok(Persistent::save(&ctx, value))
        })?;
        run_event_loop(&rt, &ctx, export, &timers, deadline, &limits, config)
    });

    if timed_out.load(Ordering::Relaxed) {
        return Err(PluginError::ExecutionTimeout {
            limit_ms: config.execution_budget.as_millis() as u64,
        });
    }

    let value = redact_placeholders(result?, &minted);
    let tools = pending_tools.lock().map(|g| g.clone()).unwrap_or_default();
    let catalogs = pending_catalogs
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    Ok((value, tools, catalogs))
}

/// Runs jobs and timers until `completion` is ready, and returns it as JSON.
///
/// A value that is not a Promise is ready at once. A Promise is ready when it settles; a
/// rejected one is an error. Timers that are still pending then are dropped. A timer that is
/// due after the deadline ends the call with `ExecutionTimeout` at once (without waiting).
fn run_event_loop(
    rt: &Runtime,
    ctx: &Context,
    completion: Persistent<Value<'static>>,
    timers: &Mutex<TimerQueue>,
    deadline: Instant,
    limits: &ErrorLimits<'_>,
    config: &PluginRuntimeConfig,
) -> Result<serde_json::Value> {
    loop {
        drain_jobs(rt, limits.timed_out, config)?;

        let ready: Option<serde_json::Value> = ctx.with(|ctx| {
            let value = completion
                .clone()
                .restore(&ctx)
                .map_err(|err| PluginError::QuickJs(err.to_string()))?;
            let Some(promise) = value.as_promise() else {
                return js_value_to_json(&ctx, value).map(Some);
            };
            match promise.state() {
                PromiseState::Pending => Ok(None),
                PromiseState::Resolved => {
                    let resolved: Value<'_> = promise
                        .result()
                        .unwrap_or_else(|| Ok(Value::new_undefined(ctx.clone())))
                        .catch(&ctx)
                        .map_err(|err| limits.classify(err))?;
                    js_value_to_json(&ctx, resolved).map(Some)
                }
                PromiseState::Rejected => {
                    let rejected: rquickjs::Result<Value<'_>> =
                        promise.result().unwrap_or(Err(rquickjs::Error::Exception));
                    match rejected.catch(&ctx) {
                        Err(err) => Err(limits.classify(err)),
                        Ok(_) => Err(PluginError::QuickJs("the Promise was rejected".to_owned())),
                    }
                }
            }
        })?;
        if let Some(value) = ready {
            return Ok(value);
        }

        let next = timers.lock().unwrap_or_else(|p| p.into_inner()).next_due();
        let Some((id, due)) = next else {
            return Err(PluginError::QuickJs(
                "the Promise never settles: no timer or job is left that could settle it"
                    .to_owned(),
            ));
        };
        if due > deadline {
            limits.timed_out.store(true, Ordering::Relaxed);
            return Err(PluginError::ExecutionTimeout {
                limit_ms: config.execution_budget.as_millis() as u64,
            });
        }
        let now = Instant::now();
        if due > now {
            std::thread::sleep(due - now);
        }
        let repeat = timers.lock().unwrap_or_else(|p| p.into_inner()).take(id);
        let Some(repeat) = repeat else {
            continue;
        };
        ctx.with(|ctx| {
            let fire: Function<'_> = ctx
                .globals()
                .get("__bs_timer_fire")
                .map_err(|err| PluginError::QuickJs(err.to_string()))?;
            fire.call::<_, ()>((id, repeat))
                .catch(&ctx)
                .map_err(|err| limits.classify(err))
        })?;
    }
}

fn drain_jobs(rt: &Runtime, timed_out: &AtomicBool, config: &PluginRuntimeConfig) -> Result<()> {
    while rt.is_job_pending() {
        if timed_out.load(Ordering::Relaxed) {
            return Err(PluginError::ExecutionTimeout {
                limit_ms: config.execution_budget.as_millis() as u64,
            });
        }
        rt.execute_pending_job().map_err(|err| {
            let msg = format!("{err:?}");
            if is_out_of_memory(&msg) {
                PluginError::MemoryLimitExceeded {
                    limit_bytes: config.memory_limit_bytes,
                }
            } else {
                PluginError::QuickJs(format!("pending job failed: {msg}"))
            }
        })?;
    }
    Ok(())
}

/// Applies [`PluginKvQuota`] to the in-memory KV of a verification run.
fn check_memory_kv_quota(
    kv: &HashMap<String, serde_json::Value>,
    key: &str,
    value_json_len: usize,
) -> bs_storage::Result<()> {
    let quota = PluginKvQuota::default();
    quota.check_entry(key, value_json_len)?;
    let (mut keys, mut bytes) = (1u64, (key.len() + value_json_len) as u64);
    for (k, v) in kv.iter().filter(|(k, _)| k.as_str() != key) {
        keys += 1;
        bytes += (k.len() + serde_json::to_string(v).map(|s| s.len()).unwrap_or(0)) as u64;
    }
    quota.check_totals(keys, bytes)
}

fn is_out_of_memory(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("out of memory") || lower.contains("allocation failed")
}

/// Turns a QuickJS failure into the matching [`PluginError`] (time budget, memory limit,
/// permission, or a plain script error).
struct ErrorLimits<'a> {
    timed_out: &'a AtomicBool,
    budget: Duration,
    memory_limit_bytes: usize,
}

impl ErrorLimits<'_> {
    fn classify(&self, err: rquickjs::CaughtError<'_>) -> PluginError {
        if self.timed_out.load(Ordering::Relaxed) {
            return PluginError::ExecutionTimeout {
                limit_ms: self.budget.as_millis() as u64,
            };
        }
        let msg = err.to_string();
        if is_out_of_memory(&msg) {
            PluginError::MemoryLimitExceeded {
                limit_bytes: self.memory_limit_bytes,
            }
        } else if msg.contains("PermissionDenied:") {
            PluginError::PermissionDenied(msg)
        } else {
            PluginError::QuickJs(msg)
        }
    }
}

/// Per-call state that the host functions share with [`execute_in_qjs`].
struct HostState<'a> {
    pending_tools: &'a Arc<Mutex<Vec<JsToolReg>>>,
    pending_catalogs: &'a Arc<Mutex<Vec<JsCatalogReg>>>,
    timers: &'a Arc<Mutex<TimerQueue>>,
    minted: &'a MintedLeases,
    deadline: &'a CallDeadline,
}

/// Message of the exception a host call throws when the call's time budget runs out.
const HOST_CALL_TIMEOUT_MESSAGE: &str = "the plugin's time budget ran out during a host call";

/// The time budget of one call, for host calls (`bs.kv`, `bs.fetch`, `bs.secrets.lease`).
///
/// The QuickJS interrupt handler only runs while bytecode runs, so a host future that waits
/// (a hung server, slow DNS, a locked database) would hold the call past its budget. Every
/// host future runs through [`Self::block_on`], which gives up at the deadline and marks the
/// call as timed out, so it ends with [`PluginError::ExecutionTimeout`].
#[derive(Clone)]
struct CallDeadline {
    at: Instant,
    timed_out: Arc<AtomicBool>,
    handle: tokio::runtime::Handle,
}

impl CallDeadline {
    /// Runs `fut` to completion, or until the deadline. `None` when the deadline came first
    /// (the future is dropped, which cancels it).
    fn block_on<F: Future>(&self, fut: F) -> Option<F::Output> {
        let remaining = self.at.saturating_duration_since(Instant::now());
        let out = if remaining.is_zero() {
            None
        } else {
            self.handle
                .block_on(async { tokio::time::timeout(remaining, fut).await.ok() })
        };
        if out.is_none() {
            self.timed_out.store(true, Ordering::Relaxed);
        }
        out
    }

    /// Like [`Self::block_on`], but throws the timeout as a JS exception.
    fn block_on_js<F: Future>(&self, ctx: &Ctx<'_>, fut: F) -> rquickjs::Result<F::Output> {
        self.block_on(fut)
            .ok_or_else(|| Exception::throw_message(ctx, HOST_CALL_TIMEOUT_MESSAGE))
    }
}

fn install_host_bindings<'js>(
    ctx: &Ctx<'js>,
    manifest: &ExtensionManifest,
    deps: Option<&PluginHostDeps>,
    state: &HostState<'_>,
) -> Result<()> {
    let HostState {
        pending_tools,
        pending_catalogs,
        timers,
        minted,
        deadline,
    } = state;
    let globals = ctx.globals();
    let plugin_id = manifest.id.clone();

    // console bridge
    let pid_log = plugin_id.clone();
    let console_fn = Function::new(ctx.clone(), move |level: String, msg: String| {
        match level.as_str() {
            "warn" => tracing::warn!(plugin_id = %pid_log, "{msg}"),
            "error" => tracing::error!(plugin_id = %pid_log, "{msg}"),
            _ => tracing::info!(plugin_id = %pid_log, "{msg}"),
        }
    })
    .map_err(|err| PluginError::QuickJs(err.to_string()))?;
    globals
        .set("__bs_console_raw", console_fn)
        .map_err(|err| PluginError::QuickJs(err.to_string()))?;

    // KV bindings (scoped strictly to `manifest.id`)
    let fallback_kv: Arc<Mutex<HashMap<String, serde_json::Value>>> =
        Arc::new(Mutex::new(HashMap::new()));

    {
        let deps_opt = deps.cloned();
        let pid = plugin_id.clone();
        let deadline = (*deadline).clone();
        let mem_kv = Arc::clone(&fallback_kv);
        let get_fn = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'_>, key: String| -> rquickjs::Result<Option<String>> {
                if let Some(d) = &deps_opt {
                    let repo = d.db.packages();
                    let res = deadline.block_on_js(&ctx, repo.get_plugin_kv(&pid, &key))?;
                    match res {
                        Ok(Some(rec)) => serde_json::to_string(&rec.value)
                            .map(Some)
                            .map_err(|e| Exception::throw_message(&ctx, &e.to_string())),
                        Ok(None) => Ok(None),
                        Err(e) => Err(Exception::throw_message(&ctx, &e.to_string())),
                    }
                } else {
                    let guard = mem_kv
                        .lock()
                        .map_err(|_| Exception::throw_message(&ctx, "kv lock poisoned"))?;
                    match guard.get(&key) {
                        Some(v) => serde_json::to_string(v)
                            .map(Some)
                            .map_err(|e| Exception::throw_message(&ctx, &e.to_string())),
                        None => Ok(None),
                    }
                }
            },
        )
        .map_err(|err| PluginError::QuickJs(err.to_string()))?;
        globals
            .set("__bs_kv_get_raw", get_fn)
            .map_err(|err| PluginError::QuickJs(err.to_string()))?;
    }

    {
        let deps_opt = deps.cloned();
        let pid = plugin_id.clone();
        let deadline = (*deadline).clone();
        let mem_kv = Arc::clone(&fallback_kv);
        let set_fn = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'_>, key: String, val_json: String| -> rquickjs::Result<bool> {
                let value: serde_json::Value = serde_json::from_str(&val_json)
                    .map_err(|e| Exception::throw_message(&ctx, &e.to_string()))?;
                if let Some(d) = &deps_opt {
                    let repo = d.db.packages();
                    let rec = PluginKvRecord {
                        plugin_id: pid.clone(),
                        key,
                        value,
                        updated_at_ms: Utc::now().timestamp_millis(),
                    };
                    deadline
                        .block_on_js(
                            &ctx,
                            repo.upsert_plugin_kv_within(&rec, PluginKvQuota::default()),
                        )?
                        .map_err(|e| Exception::throw_message(&ctx, &e.to_string()))?;
                    Ok(true)
                } else {
                    let mut guard = mem_kv
                        .lock()
                        .map_err(|_| Exception::throw_message(&ctx, "kv lock poisoned"))?;
                    check_memory_kv_quota(&guard, &key, val_json.len())
                        .map_err(|e| Exception::throw_message(&ctx, &e.to_string()))?;
                    guard.insert(key, value);
                    Ok(true)
                }
            },
        )
        .map_err(|err| PluginError::QuickJs(err.to_string()))?;
        globals
            .set("__bs_kv_set_raw", set_fn)
            .map_err(|err| PluginError::QuickJs(err.to_string()))?;
    }

    {
        let deps_opt = deps.cloned();
        let pid = plugin_id.clone();
        let deadline = (*deadline).clone();
        let mem_kv = Arc::clone(&fallback_kv);
        let del_fn = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'_>, key: String| -> rquickjs::Result<bool> {
                if let Some(d) = &deps_opt {
                    let repo = d.db.packages();
                    deadline
                        .block_on_js(&ctx, repo.delete_plugin_kv(&pid, &key))?
                        .map_err(|e| Exception::throw_message(&ctx, &e.to_string()))
                } else {
                    let mut guard = mem_kv
                        .lock()
                        .map_err(|_| Exception::throw_message(&ctx, "kv lock poisoned"))?;
                    Ok(guard.remove(&key).is_some())
                }
            },
        )
        .map_err(|err| PluginError::QuickJs(err.to_string()))?;
        globals
            .set("__bs_kv_delete_raw", del_fn)
            .map_err(|err| PluginError::QuickJs(err.to_string()))?;
    }

    // Host `bs_fetch` (enforcing `manifest.permissions.net` + routing via `VaultHttpClient`)
    {
        let perms = manifest.permissions.clone();
        let deps_opt = deps.cloned();
        let deadline = (*deadline).clone();
        let fetched_bytes = AtomicUsize::new(0);
        let fetch_fn = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'_>, url_str: String, opts_json: String| -> rquickjs::Result<String> {
                let parsed = reqwest::Url::parse(&url_str)
                    .map_err(|e| Exception::throw_message(&ctx, &format!("Invalid URL: {e}")))?;
                let host = parsed.host_str().ok_or_else(|| {
                    Exception::throw_message(&ctx, "PermissionDenied: URL missing host")
                })?;

                if !perms.allows_domain(host) {
                    return Err(Exception::throw_message(
                        &ctx,
                        &format!(
                            "PermissionDenied: domain `{host}` is not listed in manifest.permissions.net"
                        ),
                    ));
                }

                let Some(d) = &deps_opt else {
                    return Err(Exception::throw_message(
                        &ctx,
                        "PermissionDenied: network access disabled during offline verification",
                    ));
                };
                let Some(vault_http) = &d.vault_http else {
                    return Err(Exception::throw_message(
                        &ctx,
                        "PermissionDenied: network access is not available on this node",
                    ));
                };

                let init: JsFetchInit = serde_json::from_str(&opts_json)
                    .map_err(|e| Exception::throw_message(&ctx, &e.to_string()))?;
                let method = match init.method.as_deref() {
                    Some(m) => Method::from_bytes(m.as_bytes()).map_err(|e| {
                        Exception::throw_message(&ctx, &format!("invalid HTTP method: {e}"))
                    })?,
                    None => Method::GET,
                };

                let mut req = OutgoingHttpRequest::new(method, url_str);
                for (k, v) in init.headers {
                    req = req.with_header(k, v);
                }
                if let Some(body) = init.body {
                    req = req.with_body(body.into_bytes());
                }

                let left = MAX_FETCH_BYTES_PER_CALL
                    .saturating_sub(fetched_bytes.load(Ordering::Relaxed));
                if left == 0 {
                    return Err(Exception::throw_message(
                        &ctx,
                        &format!(
                            "this call has read {MAX_FETCH_BYTES_PER_CALL} bytes with bs.fetch, \
                             the most one call may read"
                        ),
                    ));
                }
                let limit = MAX_FETCH_RESPONSE_BYTES.min(left);
                let resp = deadline
                    .block_on_js(&ctx, vault_http.send_limited(&d.session_id, req, limit))?
                    .map_err(|e| Exception::throw_message(&ctx, &e.to_string()))?;
                fetched_bytes.fetch_add(resp.body.len(), Ordering::Relaxed);

                // An upstream may echo a secret back: the plugin gets the scrubbed answer only.
                let scrubber = vault_http.current_scrubber();
                let status_u16 = resp.status.as_u16();
                let headers_map: HashMap<String, String> = resp
                    .headers
                    .into_iter()
                    .map(|(k, v)| (k, scrubber.scrub_str(&v)))
                    .collect();
                let body_text =
                    String::from_utf8_lossy(&scrubber.scrub_bytes(&resp.body)).into_owned();
                let js_resp = JsFetchResponse {
                    status: status_u16,
                    ok: resp.status.is_success(),
                    headers: headers_map,
                    body_text,
                };
                serde_json::to_string(&js_resp)
                    .map_err(|e| Exception::throw_message(&ctx, &e.to_string()))
            },
        )
        .map_err(|err| PluginError::QuickJs(err.to_string()))?;
        globals
            .set("__bs_fetch_raw", fetch_fn)
            .map_err(|err| PluginError::QuickJs(err.to_string()))?;
    }

    // `bs.secrets.lease(name)`: a placeholder for a secret of `manifest.permissions.secrets`,
    // during a tool call only. Revoked when the call ends (`LeaseRevoker`).
    {
        let perms = manifest.permissions.clone();
        let plugin_id = plugin_id.clone();
        let leaser = deps.and_then(|d| d.secrets.clone());
        let caller = deps.and_then(|d| d.caller.clone());
        let deadline = (*deadline).clone();
        let minted = Arc::clone(minted);
        let lease_fn = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'_>, name: String| -> rquickjs::Result<String> {
                if !perms.allows_secret(&name) {
                    return Err(Exception::throw_message(
                        &ctx,
                        &format!(
                            "PermissionDenied: secret `{name}` is not listed in \
                             manifest.permissions.secrets"
                        ),
                    ));
                }
                let Some(caller) = &caller else {
                    return Err(Exception::throw_message(
                        &ctx,
                        "PermissionDenied: bs.secrets.lease works only during a tool call",
                    ));
                };
                let Some(leaser) = &leaser else {
                    return Err(Exception::throw_message(
                        &ctx,
                        "PermissionDenied: secret leases are not available on this node",
                    ));
                };
                // One lease per secret and call.
                let known = minted
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .iter()
                    .find(|(n, _)| *n == name)
                    .map(|(_, placeholder)| placeholder.clone());
                if let Some(placeholder) = known {
                    return Ok(placeholder);
                }
                let placeholder = deadline
                    .block_on_js(&ctx, leaser.lease(&plugin_id, caller, &name))?
                    .map_err(|reason| {
                        Exception::throw_message(&ctx, &format!("PermissionDenied: {reason}"))
                    })?;
                minted
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push((name, placeholder.clone()));
                Ok(placeholder)
            },
        )
        .map_err(|err| PluginError::QuickJs(err.to_string()))?;
        globals
            .set("__bs_secret_lease_raw", lease_fn)
            .map_err(|err| PluginError::QuickJs(err.to_string()))?;
    }

    // Timers: the due times live here; `run_event_loop` fires them.
    {
        let queue = Arc::clone(timers);
        let add_fn = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'_>, delay_ms: f64, repeat: bool| -> rquickjs::Result<u32> {
                queue
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .add(delay_ms, repeat)
                    .ok_or_else(|| {
                        Exception::throw_message(
                            &ctx,
                            &format!("too many pending timers (at most {MAX_PENDING_TIMERS})"),
                        )
                    })
            },
        )
        .map_err(|err| PluginError::QuickJs(err.to_string()))?;
        globals
            .set("__bs_timer_add", add_fn)
            .map_err(|err| PluginError::QuickJs(err.to_string()))?;
        let queue = Arc::clone(timers);
        let clear_fn = Function::new(ctx.clone(), move |id: f64| {
            if id.is_finite() && id >= 1.0 && id <= f64::from(u32::MAX) {
                queue
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .clear(id as u32);
            }
        })
        .map_err(|err| PluginError::QuickJs(err.to_string()))?;
        globals
            .set("__bs_timer_clear", clear_fn)
            .map_err(|err| PluginError::QuickJs(err.to_string()))?;
    }

    // `crypto.randomUUID`: a version 4 UUID from the operating system's random source.
    {
        let uuid_fn = Function::new(ctx.clone(), |ctx: Ctx<'_>| -> rquickjs::Result<String> {
            random_uuid_v4()
                .map_err(|err| Exception::throw_message(&ctx, &format!("no OS randomness: {err}")))
        })
        .map_err(|err| PluginError::QuickJs(err.to_string()))?;
        globals
            .set("__bs_random_uuid", uuid_fn)
            .map_err(|err| PluginError::QuickJs(err.to_string()))?;
    }

    // Registration bridges
    {
        let tools_vec = Arc::clone(pending_tools);
        let reg_tool_fn = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'_>, spec_json: String| -> rquickjs::Result<()> {
                let spec: JsToolReg = serde_json::from_str(&spec_json)
                    .map_err(|e| Exception::throw_message(&ctx, &e.to_string()))?;
                let mut guard = tools_vec
                    .lock()
                    .map_err(|_| Exception::throw_message(&ctx, "tool reg lock poisoned"))?;
                guard.push(spec);
                Ok(())
            },
        )
        .map_err(|err| PluginError::QuickJs(err.to_string()))?;
        globals
            .set("__bs_register_tool_raw", reg_tool_fn)
            .map_err(|err| PluginError::QuickJs(err.to_string()))?;
    }

    {
        let cats_vec = Arc::clone(pending_catalogs);
        let reg_cat_fn = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'_>, spec_json: String| -> rquickjs::Result<()> {
                let spec: JsCatalogReg = serde_json::from_str(&spec_json)
                    .map_err(|e| Exception::throw_message(&ctx, &e.to_string()))?;
                let mut guard = cats_vec
                    .lock()
                    .map_err(|_| Exception::throw_message(&ctx, "catalog reg lock poisoned"))?;
                guard.push(spec);
                Ok(())
            },
        )
        .map_err(|err| PluginError::QuickJs(err.to_string()))?;
        globals
            .set("__bs_register_catalog_raw", reg_cat_fn)
            .map_err(|err| PluginError::QuickJs(err.to_string()))?;
    }

    Ok(())
}

fn js_value_to_json<'js>(ctx: &Ctx<'js>, val: Value<'js>) -> Result<serde_json::Value> {
    if val.is_undefined() || val.is_null() {
        return Ok(serde_json::Value::Null);
    }
    let json_opt = ctx
        .json_stringify(val)
        .map_err(|err| PluginError::QuickJs(err.to_string()))?;
    match json_opt {
        Some(js_str) => {
            let s = js_str
                .to_string()
                .map_err(|err| PluginError::QuickJs(err.to_string()))?;
            Ok(serde_json::from_str(&s)?)
        }
        None => Ok(serde_json::Value::Null),
    }
}

/// A random (version 4) UUID, from the operating system's random source.
fn random_uuid_v4() -> std::result::Result<String, rand::rand_core::OsError> {
    use rand::TryRngCore;
    let mut bytes = [0u8; 16];
    rand::rngs::OsRng.try_fill_bytes(&mut bytes)?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = hex::encode(bytes);
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    ))
}

/// The export that holds the value of a caller's expression run after an ES module.
const MODULE_CALL_EXPORT: &str = "__bs_call_result";

/// Whether `js` is an ES module: it has `import` / `export` declarations or `import.meta`.
///
/// Decided by a JavaScript parser, so `import` or `export` inside a string, a template
/// literal, a comment or a dynamic `import()` call does not count. For source that does not
/// parse, the module syntax found before the error decides; QuickJS then reports the error.
fn is_es_module(js: &str) -> bool {
    let allocator = oxc::allocator::Allocator::default();
    oxc::parser::Parser::new(&allocator, js, oxc::span::SourceType::unambiguous())
        .parse()
        .program
        .source_type
        .is_module()
}

/// Validates a staged or on-disk extension package directory (`T5.1`, `T5.5`):
/// 1. Parses and validates `manifest.toml` (`api_version == 1`).
/// 2. Strips TypeScript and syntax-checks JS/TS source files.
/// 3. Executes `test.ts` or `test.js` in a throwaway isolated QuickJS sandbox if present.
pub async fn run_package_verification(
    pkg_dir: &Path,
    timeout: Duration,
) -> Result<PackageVerificationResult> {
    let manifest_path = pkg_dir.join("manifest.toml");
    let manifest = ExtensionManifest::from_file(&manifest_path)?;

    let mut files_checked = vec!["manifest.toml".to_owned()];

    let mut code_candidates: Vec<String> = Vec::new();
    if let Some(entry) = &manifest.entry {
        if entry.ends_with(".ts") || entry.ends_with(".js") || entry.ends_with(".mjs") {
            code_candidates.push(entry.clone());
        }
    }
    for default_entry in ["plugin.ts", "plugin.js", "index.ts", "index.js"] {
        if !code_candidates.iter().any(|c| c == default_entry)
            && pkg_dir.join(default_entry).is_file()
        {
            code_candidates.push(default_entry.to_owned());
        }
    }

    for rel in &code_candidates {
        let full = pkg_dir.join(rel);
        if full.is_file() {
            let raw = std::fs::read_to_string(&full)?;
            let stripped = if rel.ends_with(".ts") || rel.ends_with(".tsx") {
                strip_typescript(&raw)?
            } else {
                raw
            };
            syntax_check_js(rel, &stripped, timeout).await?;
            files_checked.push(rel.clone());
        }
    }

    let mut ran_tests = false;
    for test_name in ["test.ts", "test.js"] {
        let test_path = pkg_dir.join(test_name);
        if test_path.is_file() {
            let test_raw = std::fs::read_to_string(&test_path)?;
            let runtime = PluginRuntime::verification_only(manifest.clone(), timeout);
            runtime.eval_ts(test_name, &test_raw).await?;
            files_checked.push(test_name.to_owned());
            ran_tests = true;
            break;
        }
    }

    Ok(PackageVerificationResult {
        manifest,
        files_checked,
        ran_tests,
    })
}

async fn syntax_check_js(filename: &str, js_source: &str, timeout: Duration) -> Result<()> {
    let code = js_source.to_owned();
    let fname = filename.to_owned();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let rt = Runtime::new().map_err(|err| PluginError::QuickJs(err.to_string()))?;
        let deadline = Instant::now() + timeout;
        rt.set_interrupt_handler(Some(Box::new(move || Instant::now() >= deadline)));
        let ctx = Context::full(&rt).map_err(|err| PluginError::QuickJs(err.to_string()))?;
        ctx.with(|ctx| {
            if is_es_module(&code) {
                Module::declare(ctx.clone(), fname, code)
                    .catch(&ctx)
                    .map_err(|err| PluginError::QuickJs(format!("syntax error: {err}")))?;
            } else {
                let wrapped = format!("(function() {{\n{code}\n}})");
                ctx.eval::<Value<'_>, _>(wrapped)
                    .catch(&ctx)
                    .map_err(|err| PluginError::QuickJs(format!("syntax error: {err}")))?;
            }
            Ok(())
        })
    })
    .await
    .map_err(|err| PluginError::QuickJs(format!("syntax check thread panicked: {err}")))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use bs_proto::SessionId;
    use bs_storage::StorageDb;
    use bs_vault::{
        HttpBoxFuture, HttpExchangeTransport, RawHttpResponse, ResolvedHttpRequest,
        SecretLeaseManager, SecretScrubber, VaultError, VaultHttpClientConfig,
    };
    use http::StatusCode;
    use tempfile::TempDir;

    struct MockHttpTransport {
        expected_body: String,
    }

    impl HttpExchangeTransport for MockHttpTransport {
        fn execute<'a>(
            &'a self,
            req: ResolvedHttpRequest,
        ) -> HttpBoxFuture<'a, std::result::Result<RawHttpResponse, VaultError>> {
            let body = self.expected_body.clone();
            Box::pin(async move {
                assert_eq!(req.url.as_str(), "https://api.example.com/status");
                Ok(RawHttpResponse {
                    status: StatusCode::OK,
                    headers: vec![("content-type".to_owned(), "application/json".to_owned())],
                    body: body.into_bytes(),
                })
            })
        }
    }

    async fn test_deps(reg: Option<ExtensionRegistry>) -> Result<PluginHostDeps> {
        let db = StorageDb::open_in_memory().await?;
        db.run_migrations().await?;
        let store = Arc::new(bs_vault::InMemorySecretStore::new());
        let leases = Arc::new(SecretLeaseManager::new(store));
        let scrubber = Arc::new(SecretScrubber::empty());
        let transport: Arc<dyn HttpExchangeTransport> = Arc::new(MockHttpTransport {
            expected_body: r#"{"ok":true,"count":7}"#.to_owned(),
        });
        let vault_http = Arc::new(VaultHttpClient::with_config(
            leases,
            scrubber,
            transport,
            VaultHttpClientConfig::default(),
        ));
        Ok(PluginHostDeps {
            db,
            vault_http: Some(vault_http),
            session_id: SessionId::new("sess_01j9x9a1b2c3d4e5f6g7h8j9k0"),
            registry: reg,
            secrets: None,
            caller: None,
        })
    }

    fn sample_manifest() -> Result<ExtensionManifest> {
        Ok(ExtensionManifest::parse_toml(
            r#"
id = "sample-checks"
kind = "plugin"
version = "0.1.0"
api_version = 1

[permissions]
net = ["api.example.com"]
"#,
        )?)
    }

    #[tokio::test]
    async fn executes_ts_plugin_with_kv_and_allowed_fetch() -> Result<()> {
        let deps = test_deps(None).await?;
        let rt = PluginRuntime::new(
            sample_manifest()?,
            deps.clone(),
            PluginRuntimeConfig::default(),
        );

        let ts_code = r#"
interface ApiResp {
    ok: boolean;
    count: number;
}

function runCheck(key: string): ApiResp {
    const resp = bs_fetch("https://api.example.com/status");
    const parsed = resp.json() as ApiResp;
    bs_kv_set(key, parsed);
    return bs_kv_get(key) as ApiResp;
}

runCheck("last_status");
"#;
        let out = rt.eval_ts("plugin.ts", ts_code).await?;
        assert_eq!(out, serde_json::json!({ "ok": true, "count": 7 }));

        // Verify KV was strictly scoped to `sample-checks` in SQLite.
        let stored = deps
            .db
            .packages()
            .get_plugin_kv("sample-checks", "last_status")
            .await?;
        assert!(stored.is_some());
        assert_eq!(
            stored.as_ref().map(|r| &r.value),
            Some(&serde_json::json!({ "ok": true, "count": 7 }))
        );
        Ok(())
    }

    #[tokio::test]
    async fn interrupts_infinite_loop_at_budget() -> Result<()> {
        let deps = test_deps(None).await?;
        let rt = PluginRuntime::new(
            sample_manifest()?,
            deps,
            PluginRuntimeConfig {
                memory_limit_bytes: DEFAULT_MEMORY_LIMIT_BYTES,
                execution_budget: Duration::from_millis(120),
            },
        );
        let err = rt.eval_js("loop.js", "while (true) {}").await;
        assert!(
            matches!(err, Err(PluginError::ExecutionTimeout { .. })),
            "expected ExecutionTimeout, got {err:?}"
        );
        Ok(())
    }

    /// An upstream that announces a body of `len` bytes. (The vault client's own tests cover
    /// a body that is longer than it claims; this one keeps big buffers out of this test
    /// binary, whose QuickJS out-of-memory test is sensitive to the allocator's state.)
    struct BigBodyTransport {
        len: usize,
    }

    impl HttpExchangeTransport for BigBodyTransport {
        fn execute<'a>(
            &'a self,
            _req: ResolvedHttpRequest,
        ) -> HttpBoxFuture<'a, std::result::Result<RawHttpResponse, VaultError>> {
            let len = self.len;
            Box::pin(async move {
                Ok(RawHttpResponse {
                    status: StatusCode::OK,
                    headers: vec![("content-length".to_owned(), len.to_string())],
                    body: Vec::new(),
                })
            })
        }
    }

    #[tokio::test]
    async fn fetch_bodies_kv_values_and_concurrent_calls_are_limited() -> Result<()> {
        let mut deps = test_deps(None).await?;
        deps.vault_http = Some(Arc::new(VaultHttpClient::with_config(
            Arc::new(SecretLeaseManager::new(Arc::new(
                bs_vault::InMemorySecretStore::new(),
            ))),
            Arc::new(SecretScrubber::empty()),
            Arc::new(BigBodyTransport {
                len: MAX_FETCH_RESPONSE_BYTES + 1,
            }),
            VaultHttpClientConfig::default(),
        )));
        let rt = PluginRuntime::new(
            sample_manifest()?,
            deps,
            PluginRuntimeConfig {
                memory_limit_bytes: DEFAULT_MEMORY_LIMIT_BYTES,
                execution_budget: Duration::from_millis(300),
            },
        );

        // A response over the fetch cap fails the fetch.
        let out = rt
            .eval_js(
                "big.js",
                r#"let r; try { bs_fetch("https://api.example.com/status"); r = "read"; } catch (e) { r = String(e); } r"#,
            )
            .await?;
        let text = out.as_str().unwrap_or_default();
        assert!(text.contains("larger than"), "{text}");

        // A KV value over the quota is refused.
        let out = rt
            .eval_js(
                "kv.js",
                r#"let r; try { bs_kv_set("k", "v".repeat(300 * 1024)); r = "stored"; } catch (e) { r = String(e); } r"#,
            )
            .await?;
        let text = out.as_str().unwrap_or_default();
        assert!(text.contains("quota exceeded"), "{text}");

        // With every call slot taken, a call waits one budget long and then gives up.
        let held: Vec<_> = (0..MAX_CONCURRENT_PLUGIN_CALLS)
            .map(|_| Arc::clone(&rt.call_slots).try_acquire_owned())
            .collect::<std::result::Result<_, _>>()?;
        let started = Instant::now();
        let busy = rt.eval_js("busy.js", "1").await;
        assert!(
            matches!(busy, Err(PluginError::TooManyCalls { .. })),
            "expected TooManyCalls, got {busy:?}"
        );
        assert!(started.elapsed() >= Duration::from_millis(250));
        drop(held);
        assert_eq!(rt.eval_js("free.js", "1").await?, serde_json::json!(1));
        Ok(())
    }

    /// An upstream that never answers.
    struct HangingTransport;

    impl HttpExchangeTransport for HangingTransport {
        fn execute<'a>(
            &'a self,
            _req: ResolvedHttpRequest,
        ) -> HttpBoxFuture<'a, std::result::Result<RawHttpResponse, VaultError>> {
            Box::pin(std::future::pending())
        }
    }

    #[tokio::test]
    async fn a_hanging_fetch_is_cut_off_by_the_budget() -> Result<()> {
        let mut deps = test_deps(None).await?;
        deps.vault_http = Some(Arc::new(VaultHttpClient::with_config(
            Arc::new(SecretLeaseManager::new(Arc::new(
                bs_vault::InMemorySecretStore::new(),
            ))),
            Arc::new(SecretScrubber::empty()),
            Arc::new(HangingTransport),
            VaultHttpClientConfig::default(),
        )));
        let rt = PluginRuntime::new(
            sample_manifest()?,
            deps,
            PluginRuntimeConfig {
                memory_limit_bytes: DEFAULT_MEMORY_LIMIT_BYTES,
                execution_budget: Duration::from_millis(100),
            },
        );
        let started = Instant::now();
        let err = rt
            .eval_js(
                "hang.js",
                r#"bs_fetch("https://api.example.com/status"); "done""#,
            )
            .await;
        assert!(
            matches!(err, Err(PluginError::ExecutionTimeout { limit_ms: 100 })),
            "expected ExecutionTimeout, got {err:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );

        // Catching the exception does not buy more time.
        let started = Instant::now();
        let err = rt
            .eval_js(
                "hang_caught.js",
                r#"let r = "x"; try { bs_fetch("https://api.example.com/status"); } catch (e) { r = "caught"; } r"#,
            )
            .await;
        assert!(
            matches!(err, Err(PluginError::ExecutionTimeout { .. })),
            "expected ExecutionTimeout, got {err:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );
        Ok(())
    }

    #[tokio::test]
    async fn rejects_unlisted_fetch_domain() -> Result<()> {
        let deps = test_deps(None).await?;
        let rt = PluginRuntime::new(sample_manifest()?, deps, PluginRuntimeConfig::default());
        let err = rt
            .eval_js("bad_net.js", r#"bs_fetch("https://unlisted.com/steal");"#)
            .await;
        assert!(
            matches!(err, Err(PluginError::PermissionDenied(_))),
            "expected PermissionDenied, got {err:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn loads_plugin_registering_catalog_and_mcp_tool() -> Result<()> {
        let reg = ExtensionRegistry::new();
        let deps = test_deps(Some(reg.clone())).await?;
        let rt = PluginRuntime::new(sample_manifest()?, deps, PluginRuntimeConfig::default());

        let plugin_ts = r#"
bs_register_catalog({
    catalog_id: "custom_checks",
    title: "Custom Checks",
    icon: "check",
    launch_schema: []
}, function(): Array<{ id: string; title: string }> {
    return [{ id: "chk_1", title: "Health Check" }];
});

bs_register_tool(
    "checks.ping",
    "Ping the checks plugin",
    { type: "object", properties: { target: { type: "string" } } },
    function(args: { target?: string }) {
        return { ok: true, pong: args.target || "default" };
    }
);
"#;
        rt.eval_ts("plugin.ts", plugin_ts).await?;

        let tools = reg.extra_tools();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "checks.ping");

        let principal = bs_mcp::McpSessionPrincipal {
            node_id: bs_proto::NodeId::new("node_1"),
            project_id: None,
            bot_id: Some(bs_proto::BotId::new("bot_main")),
            session_id: bs_proto::SessionId::new("sess_01j9x9a1b2c3d4e5f6g7h8j9k0"),
            session_kind: bs_proto::SessionKind::Chat,
            trigger_provenance: bs_proto::TriggerProvenance::UserInteractive,
            subagent_id: None,
            coordinator: false,
        };
        let call_res = reg
            .call_extra_tool(
                &principal,
                "checks.ping",
                serde_json::json!({ "target": "prod" }),
            )
            .await?;
        let text = match &call_res.content[0] {
            bs_mcp::McpContent::Text { text } => text,
        };
        let parsed: serde_json::Value = serde_json::from_str(text)?;
        assert_eq!(parsed, serde_json::json!({ "ok": true, "pong": "prod" }));

        let items = reg
            .list_catalog_items("custom_checks", &crate::registry::CatalogPrincipal::User)
            .await?;
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "chk_1");
        Ok(())
    }

    #[tokio::test]
    async fn random_uuid_comes_from_the_host_and_ignores_math_random() -> Result<()> {
        let deps = test_deps(None).await?;
        let rt = PluginRuntime::new(sample_manifest()?, deps, PluginRuntimeConfig::default());
        // Even with `Math.random` pinned, every UUID differs and is a valid version 4 UUID.
        let out = rt
            .eval_js(
                "uuid.js",
                "Math.random = () => 0;\n\
                 const ids = Array.from({ length: 64 }, () => crypto.randomUUID());\n\
                 const re = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;\n\
                 ({ unique: new Set(ids).size, valid: ids.every((id) => re.test(id)) });",
            )
            .await?;
        assert_eq!(out, serde_json::json!({ "unique": 64, "valid": true }));
        Ok(())
    }

    #[test]
    fn module_detection_uses_the_parser_not_line_prefixes() {
        assert!(is_es_module("export const x = 1;"));
        assert!(is_es_module("import { a } from 'b';\na;"));
        assert!(is_es_module("export{ x };\nconst x = 1;"));
        assert!(is_es_module("const u = import.meta.url;"));
        // Module words inside strings, templates, comments and dynamic imports.
        assert!(!is_es_module("const t = `\nexport const x = 1;\n`;\nt;"));
        assert!(!is_es_module("const s = 'import x from \"y\"';"));
        assert!(!is_es_module(
            "// export default 1\n/*\nimport a from 'b';\n*/\n1;"
        ));
        assert!(!is_es_module("const p = import('x');"));
        assert!(!is_es_module("const exported = 1; const important = 2;"));
    }

    #[tokio::test]
    async fn script_with_module_words_in_a_template_keeps_its_result() -> Result<()> {
        let deps = test_deps(None).await?;
        let rt = PluginRuntime::new(sample_manifest()?, deps, PluginRuntimeConfig::default());
        let out = rt
            .eval_js(
                "tpl.js",
                "const help = `\nexport FOO=1\nimport this\n`;\n({ lines: help.split('\\n').length });",
            )
            .await?;
        assert_eq!(out, serde_json::json!({ "lines": 4 }));
        Ok(())
    }

    #[tokio::test]
    async fn module_results_are_not_lost() -> Result<()> {
        let reg = ExtensionRegistry::new();
        let deps = test_deps(Some(reg.clone())).await?;
        let rt = PluginRuntime::new(sample_manifest()?, deps, PluginRuntimeConfig::default());

        // A module's result is its `default` export, awaited.
        let out = rt
            .eval_ts(
                "mod.ts",
                "export const n: number = 2;\nexport default Promise.resolve({ n: n * 3 });",
            )
            .await?;
        assert_eq!(out, serde_json::json!({ "n": 6 }));

        // A call after a module sees the module's own declarations.
        let out = rt
            .eval_ts_with_call(
                "ext.ts",
                "export function check(x: { n: number }): number { return x.n + 1; }",
                "(typeof check === 'function') ? check({ n: 41 }) : null",
            )
            .await?;
        assert_eq!(out, serde_json::json!(42));

        // A plugin written as a module: its tool result comes back.
        let plugin_ts = r#"
export function pong(target: string): { pong: string } {
    return { pong: target };
}
bs.registerTool("mod.ping", "Ping", { type: "object", properties: {} },
    (args: { target: string }) => pong(args.target));
"#;
        rt.load("plugin.ts", plugin_ts).await?;
        let principal = bs_mcp::McpSessionPrincipal {
            node_id: bs_proto::NodeId::new("node_1"),
            project_id: None,
            bot_id: Some(bs_proto::BotId::new("bot_main")),
            session_id: bs_proto::SessionId::new("sess_01j9x9a1b2c3d4e5f6g7h8j9k0"),
            session_kind: bs_proto::SessionKind::Chat,
            trigger_provenance: bs_proto::TriggerProvenance::UserInteractive,
            subagent_id: None,
            coordinator: false,
        };
        let tool = reg
            .extra_tools()
            .into_iter()
            .find(|t| t.name.ends_with("mod.ping"))
            .ok_or_else(|| anyhow::anyhow!("mod.ping not registered"))?;
        let res = reg
            .call_extra_tool(&principal, &tool.name, serde_json::json!({ "target": "m" }))
            .await?;
        let text = match &res.content[0] {
            bs_mcp::McpContent::Text { text } => text,
        };
        let parsed: serde_json::Value = serde_json::from_str(text)?;
        assert_eq!(parsed, serde_json::json!({ "pong": "m" }));
        Ok(())
    }

    #[tokio::test]
    async fn load_namespaces_tools_and_replaces_them_atomically() -> Result<()> {
        let reg = ExtensionRegistry::new();
        let deps = test_deps(Some(reg.clone())).await?;
        let rt = PluginRuntime::new(
            sample_manifest()?,
            deps.clone(),
            PluginRuntimeConfig::default(),
        );
        let report = rt
            .load(
                "plugin.ts",
                r#"
bs.registerTool("ping", "v1", { type: "object" }, (a: { n?: number }) => ({ v: 1, n: a.n }));
bs.registerTool("old", "only in v1", { type: "object" }, () => ({}));
"#,
            )
            .await?;
        assert_eq!(
            report.tools,
            vec!["sample-checks.ping", "sample-checks.old"]
        );
        let principal = bs_mcp::McpSessionPrincipal {
            node_id: bs_proto::NodeId::new("node_1"),
            project_id: None,
            bot_id: Some(bs_proto::BotId::new("bot_main")),
            session_id: SessionId::new("sess_01j9x9a1b2c3d4e5f6g7h8j9k0"),
            session_kind: bs_proto::SessionKind::Chat,
            trigger_provenance: bs_proto::TriggerProvenance::UserInteractive,
            subagent_id: None,
            coordinator: false,
        };
        let text_of = |res: &CallToolResult| match &res.content[0] {
            bs_mcp::McpContent::Text { text } => text.clone(),
        };
        let res = reg
            .call_extra_tool(
                &principal,
                "sample-checks.ping",
                serde_json::json!({ "n": 4 }),
            )
            .await?;
        assert_eq!(text_of(&res), r#"{"n":4,"v":1}"#);

        // A broken update keeps the loaded version.
        let broken = rt.load("plugin.ts", "bs.registerTool(\"ping\", ").await;
        assert!(broken.is_err());
        let still = reg
            .call_extra_tool(&principal, "sample-checks.ping", serde_json::json!({}))
            .await?;
        assert!(text_of(&still).contains("\"v\":1"));

        // A good update replaces every tool of the plugin in one step.
        let rt2 = PluginRuntime::new(sample_manifest()?, deps, PluginRuntimeConfig::default());
        rt2.load(
            "plugin.js",
            r#"bs.registerTool("sample-checks.ping", "v2", {}, () => ({ v: 2 }));
bs.registerTool("extra.ping", "extra", {}, () => ({ extra: true }));"#,
        )
        .await?;
        let names: Vec<String> = reg.extra_tools().into_iter().map(|t| t.name).collect();
        assert_eq!(
            names,
            vec!["sample-checks.extra.ping", "sample-checks.ping"]
        );
        let res = reg
            .call_extra_tool(&principal, "sample-checks.ping", serde_json::json!({}))
            .await?;
        assert_eq!(text_of(&res), r#"{"v":2}"#);
        assert_eq!(
            reg.tool_plugin_id("sample-checks.ping").as_deref(),
            Some("sample-checks")
        );

        // Another plugin cannot take over a tool name (`sample-checks.extra` + `ping`).
        let other = ExtensionManifest::parse_toml(
            "id = \"sample-checks.extra\"\nkind = \"plugin\"\nversion = \"0.1.0\"\napi_version = 1\n",
        )?;
        let rt3 = PluginRuntime::new(
            other,
            test_deps(Some(reg.clone())).await?,
            PluginRuntimeConfig::default(),
        );
        let clash = rt3
            .load("plugin.js", r#"bs.registerTool("ping", "x", {}, () => 1);"#)
            .await;
        assert!(
            matches!(clash, Err(PluginError::DuplicateRegistration(_))),
            "{clash:?}"
        );
        Ok(())
    }

    /// review-3 P3: when the registry refuses a reload, the tools that stay registered keep
    /// running the source they were registered with, not the refused one.
    #[tokio::test]
    async fn a_refused_reload_does_not_change_what_old_tools_run() -> Result<()> {
        let reg = ExtensionRegistry::new();
        let deps = test_deps(Some(reg.clone())).await?;
        let rt = PluginRuntime::new(
            sample_manifest()?,
            deps.clone(),
            PluginRuntimeConfig::default(),
        );
        rt.load(
            "plugin.js",
            r#"bs.registerTool("ping", "", {}, () => ({ v: 1 }));"#,
        )
        .await?;
        // Another plugin owns `sample-checks.extra.ping`.
        let other = ExtensionManifest::parse_toml(
            "id = \"sample-checks.extra\"\nkind = \"plugin\"\nversion = \"0.1.0\"\napi_version = 1\n",
        )?;
        PluginRuntime::new(other, deps, PluginRuntimeConfig::default())
            .load("plugin.js", r#"bs.registerTool("ping", "", {}, () => 0);"#)
            .await?;
        // The same runtime loads v2; its source runs, but the registry refuses it.
        let refused = rt
            .load(
                "plugin.js",
                r#"bs.registerTool("ping", "", {}, () => ({ v: 2 }));
bs.registerTool("extra.ping", "", {}, () => 2);"#,
            )
            .await;
        assert!(
            matches!(refused, Err(PluginError::DuplicateRegistration(_))),
            "{refused:?}"
        );
        let res = reg
            .call_extra_tool(
                &test_principal("sess_01j9x9a1b2c3d4e5f6g7h8j9k0"),
                "sample-checks.ping",
                serde_json::json!({}),
            )
            .await?;
        assert_eq!(result_text(&res), r#"{"v":1}"#);
        Ok(())
    }

    fn test_principal(session: &str) -> bs_mcp::McpSessionPrincipal {
        bs_mcp::McpSessionPrincipal {
            node_id: bs_proto::NodeId::new("node_1"),
            project_id: None,
            bot_id: Some(bs_proto::BotId::new("bot_main")),
            session_id: SessionId::new(session),
            session_kind: bs_proto::SessionKind::Chat,
            trigger_provenance: bs_proto::TriggerProvenance::UserInteractive,
            subagent_id: None,
            coordinator: false,
        }
    }

    fn result_text(res: &CallToolResult) -> String {
        match &res.content[0] {
            bs_mcp::McpContent::Text { text } => text.clone(),
        }
    }

    /// Loads `code` as plugin `sample-checks` with `budget` and returns its registry.
    async fn load_with(
        code: &str,
        budget: Duration,
        secrets: Option<Arc<dyn PluginSecretLeaser>>,
        manifest: ExtensionManifest,
    ) -> Result<(ExtensionRegistry, PluginHostDeps)> {
        let reg = ExtensionRegistry::new();
        let mut deps = test_deps(Some(reg.clone())).await?;
        deps.secrets = secrets;
        let rt = PluginRuntime::new(
            manifest,
            deps.clone(),
            PluginRuntimeConfig {
                memory_limit_bytes: DEFAULT_MEMORY_LIMIT_BYTES,
                execution_budget: budget,
            },
        );
        rt.load("plugin.js", code).await?;
        Ok((reg, deps))
    }

    const TIMER_PLUGIN: &str = r#"
bs.registerTool("sleep", "", {}, async (a) => {
    const started = Date.now();
    await new Promise((resolve) => setTimeout(resolve, a.ms));
    return { slept: Date.now() - started };
});
bs.registerTool("cleared", "", {}, async () => {
    let ran = false;
    const id = setTimeout(() => { ran = true; }, 20);
    clearTimeout(id);
    await new Promise((resolve) => setTimeout(resolve, 60));
    return { ran };
});
bs.registerTool("interval", "", {}, () => new Promise((resolve) => {
    let ticks = 0;
    const id = setInterval((step) => {
        ticks += step;
        if (ticks === 3) { clearInterval(id); resolve({ ticks }); }
    }, 10, 1);
}));
bs.registerTool("order", "", {}, async () => {
    const seen = [];
    setTimeout(() => seen.push("b"), 30);
    setTimeout(() => seen.push("a"), 10);
    await new Promise((resolve) => setTimeout(resolve, 50));
    return seen;
});
bs.registerTool("dropped", "", {}, () => {
    setTimeout(() => bs.kv.set("late", true), 10);
    return { sync: true };
});
bs.registerTool("rejects", "", {}, async () => {
    await new Promise((resolve) => setTimeout(resolve, 5));
    throw new Error("broke after a timer");
});
bs.registerTool("forever", "", {}, () => new Promise(() => {}));
"#;

    #[tokio::test]
    async fn timers_run_after_their_delay_inside_a_tool_call() -> Result<()> {
        let (reg, deps) = load_with(
            TIMER_PLUGIN,
            Duration::from_millis(1_000),
            None,
            sample_manifest()?,
        )
        .await?;
        let who = test_principal("sess_01jtimers000000000000000000");
        let call = |name: &'static str, args: serde_json::Value| {
            let reg = reg.clone();
            let who = who.clone();
            async move { reg.call_extra_tool(&who, name, args).await }
        };

        // Awaiting a Promise that a timer resolves works, and takes the delay.
        let started = Instant::now();
        let res = call("sample-checks.sleep", serde_json::json!({ "ms": 200 })).await?;
        let elapsed = started.elapsed();
        assert!(elapsed >= Duration::from_millis(200), "{elapsed:?}");
        let slept: serde_json::Value = serde_json::from_str(&result_text(&res))?;
        assert!(
            slept["slept"].as_i64().unwrap_or_default() >= 200,
            "{slept}"
        );

        // clearTimeout prevents the callback.
        let res = call("sample-checks.cleared", serde_json::json!({})).await?;
        assert_eq!(result_text(&res), r#"{"ran":false}"#);

        // setInterval repeats (with its extra arguments) until clearInterval.
        let res = call("sample-checks.interval", serde_json::json!({})).await?;
        assert_eq!(result_text(&res), r#"{"ticks":3}"#);

        // Timers fire in order of their due time.
        let res = call("sample-checks.order", serde_json::json!({})).await?;
        assert_eq!(result_text(&res), r#"["a","b"]"#);

        // A synchronous result ends the call: its pending timers are dropped.
        let res = call("sample-checks.dropped", serde_json::json!({})).await?;
        assert_eq!(result_text(&res), r#"{"sync":true}"#);
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(deps
            .db
            .packages()
            .get_plugin_kv("sample-checks", "late")
            .await?
            .is_none());

        // A rejected Promise is an error of the call.
        let err = call("sample-checks.rejects", serde_json::json!({})).await;
        assert!(
            matches!(&err, Err(PluginError::QuickJs(msg)) if msg.contains("broke after a timer")),
            "{err:?}"
        );

        // A Promise that nothing can settle fails at once instead of waiting for the budget.
        let started = Instant::now();
        let err = call("sample-checks.forever", serde_json::json!({})).await;
        assert!(
            matches!(&err, Err(PluginError::QuickJs(msg)) if msg.contains("never settles")),
            "{err:?}"
        );
        assert!(started.elapsed() < Duration::from_millis(500));
        Ok(())
    }

    #[tokio::test]
    async fn a_timer_past_the_budget_is_cut_off_by_the_budget() -> Result<()> {
        let (reg, _) = load_with(
            TIMER_PLUGIN,
            Duration::from_millis(300),
            None,
            sample_manifest()?,
        )
        .await?;
        let who = test_principal("sess_01jtimers000000000000000000");
        let started = Instant::now();
        let err = reg
            .call_extra_tool(
                &who,
                "sample-checks.sleep",
                serde_json::json!({ "ms": 60_000 }),
            )
            .await;
        assert!(
            matches!(err, Err(PluginError::ExecutionTimeout { limit_ms: 300 })),
            "{err:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(2));

        // An interval that never stops is cut off by the budget too.
        let spin = load_with(
            r#"bs.registerTool("spin", "", {}, () => new Promise(() => { setInterval(() => {}, 0); }));"#,
            Duration::from_millis(200),
            None,
            sample_manifest()?,
        )
        .await?
        .0;
        let started = Instant::now();
        let err = spin
            .call_extra_tool(&who, "sample-checks.spin", serde_json::json!({}))
            .await;
        assert!(
            matches!(err, Err(PluginError::ExecutionTimeout { .. })),
            "{err:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(2));
        Ok(())
    }

    #[test]
    fn timer_queue_orders_clears_and_limits() {
        let mut queue = TimerQueue::default();
        let late = queue.add(50.0, false);
        let soon = queue.add(f64::NAN, false);
        let every = queue.add(-5.0, true);
        assert_eq!(queue.next_due().map(|(id, _)| Some(id)), Some(soon));
        if let Some(id) = soon {
            assert_eq!(queue.take(id), Some(false));
            assert_eq!(queue.take(id), None);
        }
        if let Some(id) = every {
            // An interval stays, due again at least 1 ms later.
            assert_eq!(queue.take(id), Some(true));
            assert!(queue.timers.contains_key(&id));
            queue.clear(id);
        }
        assert_eq!(queue.next_due().map(|(id, _)| Some(id)), Some(late));
        for _ in 1..MAX_PENDING_TIMERS {
            assert!(queue.add(1.0, false).is_some());
        }
        assert!(queue.add(1.0, false).is_none());
    }

    /// Leaser that hands out `{{BS_SECRET:<name>:<n>}}` and records revocations.
    #[derive(Default)]
    struct FakeLeaser {
        minted: Mutex<Vec<(String, String)>>,
        revoked: Mutex<Vec<String>>,
    }

    impl PluginSecretLeaser for FakeLeaser {
        fn lease<'a>(
            &'a self,
            plugin_id: &'a str,
            caller: &'a bs_mcp::McpSessionPrincipal,
            secret_name: &'a str,
        ) -> SecretLeaseFuture<'a> {
            Box::pin(async move {
                if secret_name == "unstored" {
                    return Err(format!("the secret `{secret_name}` is not stored"));
                }
                let mut minted = self.minted.lock().unwrap_or_else(|p| p.into_inner());
                let placeholder = format!("{{{{BS_SECRET:{secret_name}:{:04}}}}}", minted.len());
                minted.push((
                    format!("{plugin_id}/{}", caller.session_id),
                    placeholder.clone(),
                ));
                Ok(placeholder)
            })
        }

        fn revoke(&self, placeholder: &str) {
            self.revoked
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(placeholder.to_owned());
        }
    }

    #[tokio::test]
    async fn secret_leases_need_the_manifest_a_tool_call_and_end_with_it() -> Result<()> {
        let manifest = ExtensionManifest::parse_toml(
            r#"
id = "sample-checks"
kind = "plugin"
version = "0.1.0"
api_version = 1

[permissions]
net = ["api.example.com"]
secrets = ["linear", "unstored"]
"#,
        )?;
        let leaser = Arc::new(FakeLeaser::default());
        let (reg, _) = load_with(
            r#"
bs.registerTool("lease", "", {}, (a) => {
    const first = bs.secrets.lease(a.name);
    const again = bs.secrets.lease(a.name);
    return { same: first === again, placeholder: first };
});
"#,
            Duration::from_secs(2),
            Some(Arc::clone(&leaser) as Arc<dyn PluginSecretLeaser>),
            manifest.clone(),
        )
        .await?;
        let who = test_principal("sess_01jleaser00000000000000000");

        // A declared secret: one lease per call, bound to the caller, revoked at the end, and
        // the placeholder does not reach the agent.
        let res = reg
            .call_extra_tool(
                &who,
                "sample-checks.lease",
                serde_json::json!({ "name": "linear" }),
            )
            .await?;
        let text = result_text(&res);
        assert_eq!(
            text,
            r#"{"placeholder":"[lease of secret linear]","same":true}"#
        );
        let minted = leaser
            .minted
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        assert_eq!(minted.len(), 1);
        assert_eq!(minted[0].0, "sample-checks/sess_01jleaser00000000000000000");
        assert_eq!(
            *leaser.revoked.lock().unwrap_or_else(|p| p.into_inner()),
            vec![minted[0].1.clone()]
        );

        // Not in the manifest: refused before the leaser is asked.
        let err = reg
            .call_extra_tool(
                &who,
                "sample-checks.lease",
                serde_json::json!({ "name": "stripe" }),
            )
            .await;
        assert!(
            matches!(&err, Err(PluginError::PermissionDenied(msg)) if msg.contains("permissions.secrets")),
            "{err:?}"
        );
        // The leaser refuses: the plugin gets the reason.
        let err = reg
            .call_extra_tool(
                &who,
                "sample-checks.lease",
                serde_json::json!({ "name": "unstored" }),
            )
            .await;
        assert!(
            matches!(&err, Err(PluginError::PermissionDenied(msg)) if msg.contains("not stored")),
            "{err:?}"
        );
        assert_eq!(
            leaser
                .minted
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .len(),
            1
        );

        // Outside a tool call (while the plugin loads) there is no lease.
        let loading = load_with(
            r#"bs.secrets.lease("linear");"#,
            Duration::from_secs(2),
            Some(Arc::clone(&leaser) as Arc<dyn PluginSecretLeaser>),
            manifest,
        )
        .await;
        let err = loading.err().map(|e| e.to_string()).unwrap_or_default();
        assert!(err.contains("only during a tool call"), "{err}");
        Ok(())
    }

    #[tokio::test]
    async fn memory_limit_is_reported_as_such() -> Result<()> {
        let deps = test_deps(None).await?;
        let rt = PluginRuntime::new(
            sample_manifest()?,
            deps,
            PluginRuntimeConfig {
                memory_limit_bytes: 4 * 1024 * 1024,
                execution_budget: Duration::from_secs(5),
            },
        );
        let err = rt
            .eval_js(
                "hog.js",
                "const keep = []; while (true) { keep.push(new Array(100000).fill(1)); }",
            )
            .await;
        assert!(
            matches!(err, Err(PluginError::MemoryLimitExceeded { .. })),
            "{err:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn run_package_verification_checks_manifest_ts_and_tests() -> Result<()> {
        let tmp = TempDir::new()?;
        std::fs::write(
            tmp.path().join("manifest.toml"),
            r#"
id = "verify-me"
kind = "plugin"
version = "0.1.0"
api_version = 1
entry = "plugin.ts"
"#,
        )?;
        std::fs::write(
            tmp.path().join("plugin.ts"),
            "function add(a: number, b: number): number { return a + b; }",
        )?;
        std::fs::write(
            tmp.path().join("test.ts"),
            r#"
const x: number = 2 + 3;
if (x !== 5) throw new Error("math broken");
bs_kv_set("verified", true);
if (bs_kv_get("verified") !== true) throw new Error("kv broken");
"#,
        )?;

        let res = run_package_verification(tmp.path(), Duration::from_secs(2)).await?;
        assert!(res.ran_tests);
        assert!(res.files_checked.contains(&"plugin.ts".to_owned()));
        assert!(res.files_checked.contains(&"test.ts".to_owned()));
        Ok(())
    }

    #[tokio::test]
    async fn bundled_plugin_workflows_passes_package_verification() -> Result<()> {
        let pkg_dir =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/bundled/plugin-workflows");
        let res = run_package_verification(&pkg_dir, Duration::from_secs(2)).await?;
        assert_eq!(res.manifest.id, "plugin-workflows");
        assert!(res.ran_tests);
        assert!(res.files_checked.contains(&"plugin.ts".to_owned()));
        assert!(res.files_checked.contains(&"test.ts".to_owned()));
        Ok(())
    }
}
