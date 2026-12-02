//! Per-plugin isolated QuickJS runtime (`T5.1`, `FR-U13`, `NFR-U2`).
//!
//! Enforces a 32 MB memory cap and 5,000 ms execution wall-time budget per invocation,
//! exposes scoped `bs_kv_{get,set,delete}` backed by `PackagesRepo`, enforces
//! `manifest.permissions.net` on `bs_fetch` routed through `VaultHttpClient`, and
//! provides `run_package_verification` for staging verification.

use crate::error::{PluginError, Result};
use crate::manifest::ExtensionManifest;
use crate::registry::{
    CatalogItem, CatalogSpec, ExtensionRegistry, LaunchParamField, PluginAgentToolSpec,
};
use crate::ts_strip::strip_typescript;
use bs_mcp::CallToolResult;
use bs_proto::SessionId;
use bs_storage::{PluginKvRecord, StorageDb};
use bs_vault::{OutgoingHttpRequest, VaultHttpClient};
use chrono::Utc;
use reqwest::Method;
use rquickjs::{CatchResultExt, Context, Ctx, Exception, Function, Module, Runtime, Value};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Default per-plugin QuickJS heap limit (32 MB).
pub const DEFAULT_MEMORY_LIMIT_BYTES: usize = 32 * 1024 * 1024;

/// Default per-invocation execution timeout (5,000 ms).
pub const DEFAULT_EXECUTION_BUDGET_MS: u64 = 5_000;

/// Host dependencies injected into a plugin's QuickJS sandbox.
#[derive(Clone)]
pub struct PluginHostDeps {
    pub db: StorageDb,
    pub vault_http: Arc<VaultHttpClient>,
    pub session_id: SessionId,
    pub registry: Option<ExtensionRegistry>,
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
    if (typeof global.crypto.randomUUID !== "function") {
        global.crypto.randomUUID = function() {
            return "xxxxxxxx-xxxx-4xxx-yxxx-xxxxxxxxxxxx".replace(/[xy]/g, function(c) {
                const r = (Math.random() * 16) | 0;
                const v = c === "x" ? r : (r & 0x3) | 0x8;
                return v.toString(16);
            });
        };
    }
    if (typeof global.setTimeout === "undefined") {
        global.setTimeout = function(fn, _ms, ...args) {
            if (typeof fn === "function") fn(...args);
            return 1;
        };
        global.clearTimeout = function() {};
    }
})(globalThis);
"#;

/// Isolated QuickJS sandbox bound to a single [`ExtensionManifest`].
#[derive(Clone)]
pub struct PluginRuntime {
    manifest: Arc<ExtensionManifest>,
    deps: Option<PluginHostDeps>,
    config: PluginRuntimeConfig,
    /// Serializes invocations when calling back into registered JS tool/catalog handlers.
    loaded_source: Arc<Mutex<Option<String>>>,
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
            loaded_source: Arc::new(Mutex::new(None)),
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
            loaded_source: Arc::new(Mutex::new(None)),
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

    /// Evaluates already-stripped JavaScript inside an isolated QuickJS runtime with
    /// memory and CPU wall-time limits enforced.
    pub async fn eval_js(&self, filename: &str, js_source: &str) -> Result<serde_json::Value> {
        let handle = tokio::runtime::Handle::current();
        let manifest = Arc::clone(&self.manifest);
        let deps = self.deps.clone();
        let config = self.config.clone();
        let code = js_source.to_owned();
        let fname = filename.to_owned();

        let (result, pending_tools, pending_catalogs) = tokio::task::spawn_blocking(move || {
            execute_in_qjs(&manifest, deps.as_ref(), &config, &fname, &code, &handle)
        })
        .await
        .map_err(|err| PluginError::QuickJs(format!("sandbox thread panicked: {err}")))??;

        if let Ok(mut guard) = self.loaded_source.lock() {
            *guard = Some(js_source.to_owned());
        }

        if let Some(reg) = self.deps.as_ref().and_then(|d| d.registry.as_ref()) {
            self.commit_registrations(reg, pending_tools, pending_catalogs)?;
        }

        Ok(result)
    }

    fn commit_registrations(
        &self,
        registry: &ExtensionRegistry,
        tools: Vec<JsToolReg>,
        catalogs: Vec<JsCatalogReg>,
    ) -> Result<()> {
        for tool in tools {
            let runtime = self.clone();
            let tool_name = tool.tool_name.clone();
            registry.register_tool(PluginAgentToolSpec {
                tool_name: tool.tool_name,
                plugin_id: self.manifest.id.clone(),
                description: tool.description,
                input_schema: tool.input_schema,
                handler: Arc::new(move |_principal, args| {
                    let rt = runtime.clone();
                    let tname = tool_name.clone();
                    Box::pin(async move {
                        let value = rt.invoke_tool_handler(&tname, args).await?;
                        CallToolResult::json(&value).map_err(PluginError::from)
                    })
                }),
            })?;
        }

        for cat in catalogs {
            let runtime = self.clone();
            let cat_id = cat.catalog_id.clone();
            registry.register_catalog(CatalogSpec {
                catalog_id: cat.catalog_id,
                plugin_id: self.manifest.id.clone(),
                title: cat.title,
                icon: cat.icon,
                launch_schema: cat.launch_schema,
                list_items_fn: Arc::new(move || {
                    let rt = runtime.clone();
                    let cid = cat_id.clone();
                    Box::pin(async move { rt.invoke_catalog_handler(&cid).await })
                }),
            })?;
        }

        Ok(())
    }

    async fn invoke_tool_handler(
        &self,
        tool_name: &str,
        args: serde_json::Value,
    ) -> Result<serde_json::Value> {
        let base_source = self
            .loaded_source
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .ok_or_else(|| PluginError::QuickJs("plugin source not loaded".to_owned()))?;
        let args_json = serde_json::to_string(&args)?;
        let tool_name_json = serde_json::to_string(tool_name)?;
        let invocation = format!(
            "{base_source}\n;(function(){{ const fn = globalThis.__bs_tool_handlers[{tool_name_json}]; if (typeof fn !== 'function') throw new Error('missing tool handler'); return fn({args_json}); }})();"
        );
        let handle = tokio::runtime::Handle::current();
        let manifest = Arc::clone(&self.manifest);
        let deps = self.deps.clone();
        let config = self.config.clone();

        let (val, _, _) = tokio::task::spawn_blocking(move || {
            execute_in_qjs(
                &manifest,
                deps.as_ref(),
                &config,
                "tool_call.js",
                &invocation,
                &handle,
            )
        })
        .await
        .map_err(|err| PluginError::QuickJs(format!("sandbox thread panicked: {err}")))??;
        Ok(val)
    }

    async fn invoke_catalog_handler(&self, catalog_id: &str) -> Result<Vec<CatalogItem>> {
        let base_source = self
            .loaded_source
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .ok_or_else(|| PluginError::QuickJs("plugin source not loaded".to_owned()))?;
        let cat_json = serde_json::to_string(catalog_id)?;
        let invocation = format!(
            "{base_source}\n;(function(){{ const fn = globalThis.__bs_catalog_handlers[{cat_json}]; if (typeof fn !== 'function') throw new Error('missing catalog handler'); return fn(); }})();"
        );
        let handle = tokio::runtime::Handle::current();
        let manifest = Arc::clone(&self.manifest);
        let deps = self.deps.clone();
        let config = self.config.clone();

        let (val, _, _) = tokio::task::spawn_blocking(move || {
            execute_in_qjs(
                &manifest,
                deps.as_ref(),
                &config,
                "catalog_list.js",
                &invocation,
                &handle,
            )
        })
        .await
        .map_err(|err| PluginError::QuickJs(format!("sandbox thread panicked: {err}")))??;
        let items: Vec<CatalogItem> = serde_json::from_value(val)?;
        Ok(items)
    }
}

fn execute_in_qjs(
    manifest: &ExtensionManifest,
    deps: Option<&PluginHostDeps>,
    config: &PluginRuntimeConfig,
    filename: &str,
    js_source: &str,
    tokio_handle: &tokio::runtime::Handle,
) -> Result<(serde_json::Value, Vec<JsToolReg>, Vec<JsCatalogReg>)> {
    let rt = Runtime::new().map_err(|err| PluginError::QuickJs(err.to_string()))?;
    rt.set_memory_limit(config.memory_limit_bytes);

    let deadline = Instant::now() + config.execution_budget;
    let timed_out = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let timed_out_flag = Arc::clone(&timed_out);
    rt.set_interrupt_handler(Some(Box::new(move || {
        if Instant::now() >= deadline {
            timed_out_flag.store(true, std::sync::atomic::Ordering::Relaxed);
            true
        } else {
            false
        }
    })));

    let ctx = Context::full(&rt).map_err(|err| PluginError::QuickJs(err.to_string()))?;
    let pending_tools: Arc<Mutex<Vec<JsToolReg>>> = Arc::new(Mutex::new(Vec::new()));
    let pending_catalogs: Arc<Mutex<Vec<JsCatalogReg>>> = Arc::new(Mutex::new(Vec::new()));

    let eval_res: Result<serde_json::Value> = ctx.with(|ctx| {
        install_host_bindings(
            &ctx,
            manifest,
            deps,
            tokio_handle,
            &pending_tools,
            &pending_catalogs,
        )?;

        ctx.eval::<(), _>(WINTERCG_SHIM_JS)
            .catch(&ctx)
            .map_err(|err| PluginError::QuickJs(format!("bootstrap failed: {err}")))?;

        let is_module = looks_like_es_module(js_source);
        let value = if is_module {
            let _promise = Module::evaluate(ctx.clone(), filename, js_source)
                .catch(&ctx)
                .map_err(|err| format_qjs_error(&timed_out, config.execution_budget, err))?;
            serde_json::Value::Null
        } else {
            let val: Value<'_> = ctx
                .eval(js_source)
                .catch(&ctx)
                .map_err(|err| format_qjs_error(&timed_out, config.execution_budget, err))?;
            js_value_to_json(&ctx, val)?
        };

        Ok(value)
    });

    if eval_res.is_ok() {
        drain_jobs(&rt, &timed_out, config.execution_budget)?;
    }

    if timed_out.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(PluginError::ExecutionTimeout {
            limit_ms: config.execution_budget.as_millis() as u64,
        });
    }

    let value = eval_res?;
    let tools = pending_tools.lock().map(|g| g.clone()).unwrap_or_default();
    let catalogs = pending_catalogs
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    Ok((value, tools, catalogs))
}

fn drain_jobs(
    rt: &Runtime,
    timed_out: &std::sync::atomic::AtomicBool,
    budget: Duration,
) -> Result<()> {
    while rt.is_job_pending() {
        if timed_out.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(PluginError::ExecutionTimeout {
                limit_ms: budget.as_millis() as u64,
            });
        }
        rt.execute_pending_job()
            .map_err(|err| PluginError::QuickJs(format!("pending job failed: {err:?}")))?;
    }
    Ok(())
}

fn format_qjs_error(
    timed_out: &std::sync::atomic::AtomicBool,
    budget: Duration,
    err: rquickjs::CaughtError<'_>,
) -> PluginError {
    if timed_out.load(std::sync::atomic::Ordering::Relaxed) {
        return PluginError::ExecutionTimeout {
            limit_ms: budget.as_millis() as u64,
        };
    }
    let msg = err.to_string();
    if msg.contains("PermissionDenied:") {
        PluginError::PermissionDenied(msg)
    } else {
        PluginError::QuickJs(msg)
    }
}

fn install_host_bindings<'js>(
    ctx: &Ctx<'js>,
    manifest: &ExtensionManifest,
    deps: Option<&PluginHostDeps>,
    tokio_handle: &tokio::runtime::Handle,
    pending_tools: &Arc<Mutex<Vec<JsToolReg>>>,
    pending_catalogs: &Arc<Mutex<Vec<JsCatalogReg>>>,
) -> Result<()> {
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
        let handle = tokio_handle.clone();
        let mem_kv = Arc::clone(&fallback_kv);
        let get_fn = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'_>, key: String| -> rquickjs::Result<Option<String>> {
                if let Some(d) = &deps_opt {
                    let repo = d.db.packages();
                    let res = handle.block_on(repo.get_plugin_kv(&pid, &key));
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
        let handle = tokio_handle.clone();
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
                    handle
                        .block_on(repo.upsert_plugin_kv(&rec))
                        .map_err(|e| Exception::throw_message(&ctx, &e.to_string()))?;
                    Ok(true)
                } else {
                    let mut guard = mem_kv
                        .lock()
                        .map_err(|_| Exception::throw_message(&ctx, "kv lock poisoned"))?;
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
        let handle = tokio_handle.clone();
        let mem_kv = Arc::clone(&fallback_kv);
        let del_fn = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'_>, key: String| -> rquickjs::Result<bool> {
                if let Some(d) = &deps_opt {
                    let repo = d.db.packages();
                    handle
                        .block_on(repo.delete_plugin_kv(&pid, &key))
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
        let handle = tokio_handle.clone();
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

                let resp = handle
                    .block_on(d.vault_http.send(&d.session_id, req))
                    .map_err(|e| Exception::throw_message(&ctx, &e.to_string()))?;

                let status_u16 = resp.status.as_u16();
                let headers_map: HashMap<String, String> = resp.headers.into_iter().collect();
                let body_text = String::from_utf8_lossy(&resp.body).into_owned();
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

fn looks_like_es_module(js: &str) -> bool {
    js.lines().any(|line| {
        let trimmed = line.trim_start();
        trimmed.starts_with("export ")
            || trimmed.starts_with("export{")
            || trimmed.starts_with("import ")
            || trimmed.starts_with("import{")
    })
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
            if looks_like_es_module(&code) {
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
            vault_http,
            session_id: SessionId::new("sess_01j9x9a1b2c3d4e5f6g7h8j9k0"),
            registry: reg,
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

        let items = reg.list_catalog_items("custom_checks").await?;
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "chk_1");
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
