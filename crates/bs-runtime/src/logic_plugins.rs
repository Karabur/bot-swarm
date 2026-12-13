//! Logic plugins in the production runtime (`T5.1`, `T5.2`, `T5.5`).
//!
//! A package of kind `plugin` (or `bundle`) loads only when Core trusts it: it ships with the
//! app (bundled), is a change the user approved (local), or its files passed the Core security
//! review (installed, [`bs_core::PackageReviews`]). [`LogicPluginHost`] runs the entry file of each one in its own QuickJS sandbox
//! ([`bs_plugins::PluginRuntime`]: 32 MB heap, 5 s per call, `bs.kv` scoped to the plugin,
//! `bs.fetch` limited to `permissions.net` and sent through the vault HTTP client,
//! `bs.secrets.lease` limited to `permissions.secrets`, real timers inside the budget).
//!
//! Tools that a plugin registers with `bs.registerTool` become Core MCP tools named
//! `<plugin_id>.<name>`. Only agent sessions listed in the plugin's `permissions.agents` see
//! and call them. A plugin that goes over its time or memory budget [`MAX_BUDGET_STRIKES`]
//! times in a row is stopped (its tools are removed) until its package changes.
//!
//! After an approved change the host loads the changed plugins again ([`LogicPluginHost::sync`]
//! compares a hash of each package tree): new calls run the new code at once; a call that is
//! running finishes with the old code.

use bs_core::PackageReviews;
use bs_mcp::{CallToolResult, McpSessionPrincipal, McpToolDefinition};
use bs_plugins::{
    compute_dir_tree_hash, plugin_entry_file, ExtensionKind, ExtensionManifest, ExtensionRegistry,
    OverlayResolver, PackageLayer, PackageScanError, PluginError, PluginHostDeps, PluginRuntime,
    PluginRuntimeConfig, PluginSecretLeaser,
};
use bs_proto::SessionId;
use bs_storage::StorageDb;
use bs_vault::VaultHttpClient;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

/// Budget violations in a row (time or memory) after which a plugin is stopped.
pub const MAX_BUDGET_STRIKES: u32 = 3;

/// State of one logic plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum LogicPluginState {
    /// Loaded; its tools and catalogs are registered.
    Loaded,
    /// The entry file failed to load. The plugin has no tools or catalogs until its package
    /// changes and loads.
    Failed { error: String },
    /// Stopped after going over its budget; no tools until the package changes.
    Stopped { reason: String },
}

/// What the host knows about one logic plugin (for status views and tests).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogicPluginInfo {
    pub id: String,
    pub version: String,
    pub layer: String,
    #[serde(flatten)]
    pub state: LogicPluginState,
    /// MCP names of the registered tools.
    pub tools: Vec<String>,
    /// Who may call the tools (`permissions.agents`).
    pub agents: Vec<String>,
    /// Bot secrets the plugin may lease during a call (`permissions.secrets`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<String>,
}

struct PluginEntry {
    manifest: ExtensionManifest,
    layer: PackageLayer,
    tree_hash: String,
    state: LogicPluginState,
    tools: Vec<String>,
    strikes: u32,
}

/// One package read from disk, ready to load.
struct PackageSource {
    manifest: ExtensionManifest,
    layer: PackageLayer,
    tree_hash: String,
    entry: Option<(String, String)>,
}

/// Runs the logic plugins of the node and exposes their tools.
pub struct LogicPluginHost {
    registry: ExtensionRegistry,
    db: StorageDb,
    vault_http: Option<Arc<VaultHttpClient>>,
    /// Mints the leases of `bs.secrets.lease` (set by the runtime). `None`: plugins cannot
    /// lease secrets.
    secrets: Mutex<Option<Arc<dyn PluginSecretLeaser>>>,
    config: Mutex<PluginRuntimeConfig>,
    plugins: Mutex<BTreeMap<String, PluginEntry>>,
    /// Package directories the last sync skipped because they did not load.
    package_errors: Mutex<Vec<PackageScanError>>,
    /// One sync at a time (reload events can come in bursts).
    sync_lock: tokio::sync::Mutex<()>,
}

impl std::fmt::Debug for LogicPluginHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LogicPluginHost")
            .field("registry", &self.registry)
            .finish_non_exhaustive()
    }
}

fn is_logic_kind(kind: ExtensionKind) -> bool {
    matches!(kind, ExtensionKind::Plugin | ExtensionKind::Bundle)
}

fn layer_name(layer: PackageLayer) -> &'static str {
    match layer {
        PackageLayer::Local => "local",
        PackageLayer::Installed => "installed",
        PackageLayer::Bundled => "bundled",
    }
}

impl LogicPluginHost {
    /// A host with an empty registry. `vault_http` is `None` when the node has no vault
    /// HTTP client; `bs.fetch` then fails.
    pub fn new(db: StorageDb, vault_http: Option<Arc<VaultHttpClient>>) -> Self {
        Self {
            registry: ExtensionRegistry::new(),
            db,
            vault_http,
            secrets: Mutex::new(None),
            config: Mutex::new(PluginRuntimeConfig::default()),
            plugins: Mutex::new(BTreeMap::new()),
            package_errors: Mutex::new(Vec::new()),
            sync_lock: tokio::sync::Mutex::new(()),
        }
    }

    /// The registry that holds the tools and catalogs of the loaded plugins (and the
    /// built-in catalogs the apps add, such as `workflows`).
    pub fn registry(&self) -> &ExtensionRegistry {
        &self.registry
    }

    /// Sets who mints the secret leases of `bs.secrets.lease`, for plugins loaded from now on.
    pub fn set_secret_leaser(&self, leaser: Arc<dyn PluginSecretLeaser>) {
        *self.secrets.lock().unwrap_or_else(|p| p.into_inner()) = Some(leaser);
    }

    /// Changes the memory and time budget for plugins loaded from now on.
    pub fn set_runtime_config(&self, config: PluginRuntimeConfig) {
        *self.config.lock().unwrap_or_else(|p| p.into_inner()) = config;
    }

    /// The plugins the host knows, sorted by identifier.
    pub fn status(&self) -> Vec<LogicPluginInfo> {
        let plugins = self.plugins.lock().unwrap_or_else(|p| p.into_inner());
        plugins
            .iter()
            .map(|(id, entry)| LogicPluginInfo {
                id: id.clone(),
                version: entry.manifest.version.to_string(),
                layer: layer_name(entry.layer).to_owned(),
                state: entry.state.clone(),
                tools: entry.tools.clone(),
                agents: entry.manifest.permissions.agents.clone(),
                secrets: entry.manifest.permissions.secrets.clone(),
            })
            .collect()
    }

    /// Package directories (of any kind) that the last [`LogicPluginHost::sync`] skipped
    /// because they did not load: a broken manifest, or a manifest `id` that is not the
    /// directory name.
    pub fn package_errors(&self) -> Vec<PackageScanError> {
        self.package_errors
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Brings the loaded plugins in line with the packages of `overlay`: loads new ones,
    /// loads changed ones again, and removes the tools of packages that are gone. Returns the
    /// status afterwards.
    ///
    /// Installed packages load only with a passing review in `reviews`.
    pub async fn sync(
        &self,
        overlay: &OverlayResolver,
        reviews: Option<Arc<PackageReviews>>,
    ) -> Vec<LogicPluginInfo> {
        let _guard = self.sync_lock.lock().await;
        let overlay = overlay.clone();
        // Reading package files is blocking work.
        let sources = match tokio::task::spawn_blocking(move || {
            read_logic_packages(&overlay, reviews.as_deref())
        })
        .await
        {
            Ok((sources, errors)) => {
                for err in &errors {
                    tracing::warn!(
                        layer = ?err.layer,
                        path = %err.path.display(),
                        error = %err.error,
                        "skipping a package that does not load"
                    );
                }
                *self
                    .package_errors
                    .lock()
                    .unwrap_or_else(|p| p.into_inner()) = errors;
                sources
            }
            Err(err) => {
                tracing::warn!(error = %err, "reading the plugin packages panicked");
                return self.status();
            }
        };

        let gone: Vec<String> = {
            let plugins = self.plugins.lock().unwrap_or_else(|p| p.into_inner());
            plugins
                .keys()
                .filter(|id| !sources.contains_key(*id))
                .cloned()
                .collect()
        };
        for id in gone {
            if let Err(err) = self.registry.unregister_plugin(&id) {
                tracing::warn!(plugin = %id, error = %err, "could not remove plugin tools");
            }
            self.plugins
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&id);
            tracing::info!(plugin = %id, "logic plugin removed");
        }

        for (id, source) in sources {
            let unchanged = self
                .plugins
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&id)
                .is_some_and(|entry| entry.tree_hash == source.tree_hash);
            if unchanged {
                continue;
            }
            self.load_one(id, source).await;
        }
        self.status()
    }

    async fn load_one(&self, id: String, source: PackageSource) {
        let started = std::time::Instant::now();
        let PackageSource {
            manifest,
            layer,
            tree_hash,
            entry,
        } = source;
        let (state, tools) = match entry {
            None => {
                // A bundle without code (or a plugin with no entry file) has nothing to run.
                if let Err(err) = self.registry.unregister_plugin(&id) {
                    tracing::warn!(plugin = %id, error = %err, "could not remove plugin tools");
                }
                (LogicPluginState::Loaded, Vec::new())
            }
            Some((filename, code)) => {
                let config = self
                    .config
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .clone();
                let runtime = PluginRuntime::new(
                    manifest.clone(),
                    PluginHostDeps {
                        db: self.db.clone(),
                        vault_http: self.vault_http.clone(),
                        // While loading, `bs.fetch` runs for no agent session: it can resolve
                        // no secret placeholder.
                        session_id: SessionId::new(format!("plugin_{id}")),
                        registry: Some(self.registry.clone()),
                        // Leases only during a tool call: the runtime sets the caller then.
                        secrets: self
                            .secrets
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .clone(),
                        caller: None,
                    },
                    config,
                );
                match runtime.load(&filename, &code).await {
                    Ok(report) => {
                        tracing::info!(
                            plugin = %id,
                            layer = layer_name(layer),
                            tools = ?report.tools,
                            elapsed_ms = started.elapsed().as_millis() as u64,
                            "logic plugin loaded"
                        );
                        (LogicPluginState::Loaded, report.tools)
                    }
                    Err(err) => {
                        tracing::warn!(plugin = %id, error = %err, "logic plugin failed to load");
                        // The approved package is not the code that is loaded: run neither.
                        if let Err(err) = self.registry.unregister_plugin(&id) {
                            tracing::warn!(plugin = %id, error = %err, "could not remove plugin tools");
                        }
                        (
                            LogicPluginState::Failed {
                                error: err.to_string(),
                            },
                            Vec::new(),
                        )
                    }
                }
            }
        };
        self.plugins
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(
                id,
                PluginEntry {
                    manifest,
                    layer,
                    tree_hash,
                    state,
                    tools,
                    strikes: 0,
                },
            );
    }

    /// `true` if `principal`'s session may use the tools of `plugin_id`.
    fn allows(&self, plugin_id: &str, principal: &McpSessionPrincipal) -> bool {
        let plugins = self.plugins.lock().unwrap_or_else(|p| p.into_inner());
        plugins.get(plugin_id).is_some_and(|entry| {
            matches!(entry.state, LogicPluginState::Loaded)
                && entry.manifest.permissions.allows_agent(
                    principal.bot_id.as_ref().map(|b| b.as_str()),
                    principal.project_id.as_ref().map(|p| p.as_str()),
                )
        })
    }

    /// The plugin tools `principal` may see.
    pub fn tools_for(&self, principal: &McpSessionPrincipal) -> Vec<McpToolDefinition> {
        self.registry
            .tools_where(|plugin_id| self.allows(plugin_id, principal))
    }

    /// `true` if `name` is a plugin tool (whoever may call it).
    pub fn has_tool(&self, name: &str) -> bool {
        self.registry.tool_plugin_id(name).is_some()
    }

    /// Calls the plugin tool `name` for `principal`. Fails when the session may not use the
    /// plugin. Counts budget violations and stops the plugin after
    /// [`MAX_BUDGET_STRIKES`] in a row. The result is not scrubbed here.
    pub async fn call(
        &self,
        principal: &McpSessionPrincipal,
        name: &str,
        arguments: serde_json::Value,
    ) -> Result<CallToolResult, String> {
        let plugin_id = self
            .registry
            .tool_plugin_id(name)
            .ok_or_else(|| format!("unknown tool `{name}`"))?;
        if !self.allows(&plugin_id, principal) {
            return Err(format!(
                "this session may not use the tools of plugin `{plugin_id}`"
            ));
        }
        let result = self
            .registry
            .call_extra_tool(principal, name, arguments)
            .await;
        let over_budget = matches!(
            result,
            Err(PluginError::ExecutionTimeout { .. } | PluginError::MemoryLimitExceeded { .. })
        );
        self.record_call(&plugin_id, over_budget, result.as_ref().err());
        result.map_err(|err| format!("plugin `{plugin_id}`: {err}"))
    }

    fn record_call(&self, plugin_id: &str, over_budget: bool, error: Option<&PluginError>) {
        let stop = {
            let mut plugins = self.plugins.lock().unwrap_or_else(|p| p.into_inner());
            let Some(entry) = plugins.get_mut(plugin_id) else {
                return;
            };
            if !over_budget {
                entry.strikes = 0;
                return;
            }
            entry.strikes += 1;
            tracing::warn!(
                plugin = %plugin_id,
                strikes = entry.strikes,
                error = %error.map(ToString::to_string).unwrap_or_default(),
                "plugin call went over its budget"
            );
            if entry.strikes < MAX_BUDGET_STRIKES {
                return;
            }
            entry.state = LogicPluginState::Stopped {
                reason: format!(
                    "went over its time or memory budget {MAX_BUDGET_STRIKES} times in a row: {}",
                    error.map(ToString::to_string).unwrap_or_default()
                ),
            };
            entry.tools.clear();
            true
        };
        if stop {
            if let Err(err) = self.registry.unregister_plugin(plugin_id) {
                tracing::warn!(plugin = %plugin_id, error = %err, "could not remove plugin tools");
            }
            tracing::error!(plugin = %plugin_id, "plugin stopped until its package changes");
        }
    }
}

/// Reads every logic plugin package of the overlay (highest layer per identifier).
/// Package directories that did not load are returned as errors; they do not stop the others.
fn read_logic_packages(
    overlay: &OverlayResolver,
    reviews: Option<&PackageReviews>,
) -> (BTreeMap<String, PackageSource>, Vec<PackageScanError>) {
    let mut out = BTreeMap::new();
    let scan = overlay.scan();
    for pkg in scan.packages {
        if !is_logic_kind(pkg.manifest.kind) {
            continue;
        }
        if !PackageReviews::may_run(reviews, &pkg) {
            tracing::warn!(plugin = %pkg.id, "plugin package is not reviewed; it is not loaded");
            continue;
        }
        let tree_hash = match compute_dir_tree_hash(&pkg.path) {
            Ok(hash) => hash,
            Err(err) => {
                tracing::warn!(plugin = %pkg.id, error = %err, "could not read plugin package");
                continue;
            }
        };
        let entry = match plugin_entry_file(&pkg.path, &pkg.manifest) {
            Some(rel) => match std::fs::read_to_string(pkg.path.join(&rel)) {
                Ok(code) => Some((rel, code)),
                Err(err) => {
                    tracing::warn!(plugin = %pkg.id, error = %err, "could not read plugin entry file");
                    continue;
                }
            },
            None => None,
        };
        out.insert(
            pkg.id.clone(),
            PackageSource {
                manifest: pkg.manifest,
                layer: pkg.layer,
                tree_hash,
                entry,
            },
        );
    }
    (out, scan.errors)
}
