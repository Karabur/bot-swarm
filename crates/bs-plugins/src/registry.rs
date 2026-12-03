//! Dynamic registry for plugin catalogs, typed launchers, agent tools, and hooks (`T5.2`, `FR-S6`, `FR-U2`).

use crate::error::{PluginError, Result};
use bs_mcp::{
    is_forbidden_tool_name, CallToolResult, McpSessionPrincipal, McpToolDefinition,
    CANONICAL_CORE_TOOL_NAMES,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, RwLock};

/// Object-safe boxed future used by dynamic plugin callbacks.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Semantic UI primitive kind for typed catalog/workflow launcher inputs (`T5.2`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LaunchParamFieldType {
    Prompt,
    FileList,
    ContextItems,
    Project,
    Bot,
    Select { options: Vec<String> },
    Boolean,
    Text,
    Number,
}

/// Typed launch parameter descriptor rendered by skins without per-plugin UI code.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LaunchParamField {
    pub name: String,
    pub label: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(flatten)]
    pub field_type: LaunchParamFieldType,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub default: Option<serde_json::Value>,
}

/// Dynamic item returned by a [`CatalogSpec`]'s list provider.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CatalogItem {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub metadata: serde_json::Value,
    #[serde(default)]
    pub inputs: Vec<LaunchParamField>,
}

/// Async callback listing items for a registered catalog.
pub type CatalogListFn =
    Arc<dyn Fn() -> BoxFuture<'static, Result<Vec<CatalogItem>>> + Send + Sync>;

/// Serializable metadata for a registered catalog (without the live callback).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CatalogDescriptor {
    pub catalog_id: String,
    pub plugin_id: String,
    pub title: String,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub launch_schema: Vec<LaunchParamField>,
}

/// Dynamic catalog registered by a plugin or built-in package (e.g., `"workflows"`).
#[derive(Clone)]
pub struct CatalogSpec {
    pub catalog_id: String,
    pub plugin_id: String,
    pub title: String,
    pub icon: Option<String>,
    pub launch_schema: Vec<LaunchParamField>,
    pub list_items_fn: CatalogListFn,
    /// `permissions.agents` of the plugin that registered the catalog. `None`: a catalog
    /// built into the app, open to every caller.
    pub agents: Option<Vec<String>>,
}

/// Who lists a catalog or launches one of its items (review-3 P8). Catalog code is plugin
/// code, so it runs only for callers the plugin's `permissions.agents` allows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogPrincipal {
    /// The user, through Bot Swarm's own UI or a paired admin device: lists every catalog.
    User,
    /// Code that is not the user (a third-party skin, an unknown window): only catalogs open
    /// to every agent (`*`) and built-in catalogs.
    Untrusted,
    /// A launch that runs for this Bot and Project: `permissions.agents` must allow them.
    Agent {
        bot_id: Option<String>,
        project_id: Option<String>,
    },
}

impl CatalogSpec {
    /// `true` if `principal` may list this catalog or launch its items.
    pub fn allows(&self, principal: &CatalogPrincipal) -> bool {
        let Some(agents) = &self.agents else {
            return true;
        };
        let perms = crate::manifest::ExtensionPermissions {
            agents: agents.clone(),
            ..Default::default()
        };
        match principal {
            CatalogPrincipal::User => true,
            CatalogPrincipal::Untrusted => agents.iter().any(|a| a.trim() == "*"),
            CatalogPrincipal::Agent { bot_id, project_id } => {
                perms.allows_agent(bot_id.as_deref(), project_id.as_deref())
            }
        }
    }
}

impl CatalogSpec {
    /// Returns the serializable descriptor portion of this catalog.
    pub fn descriptor(&self) -> CatalogDescriptor {
        CatalogDescriptor {
            catalog_id: self.catalog_id.clone(),
            plugin_id: self.plugin_id.clone(),
            title: self.title.clone(),
            icon: self.icon.clone(),
            launch_schema: self.launch_schema.clone(),
        }
    }
}

impl fmt::Debug for CatalogSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CatalogSpec")
            .field("catalog_id", &self.catalog_id)
            .field("plugin_id", &self.plugin_id)
            .field("title", &self.title)
            .field("icon", &self.icon)
            .field("launch_schema", &self.launch_schema)
            .finish_non_exhaustive()
    }
}

/// Async handler invoked when an agent calls a plugin-registered MCP tool.
pub type PluginToolHandler = Arc<
    dyn Fn(McpSessionPrincipal, serde_json::Value) -> BoxFuture<'static, Result<CallToolResult>>
        + Send
        + Sync,
>;

/// Dynamic agent tool exposed to both Native API and CLI harnesses via `bs-mcp`.
#[derive(Clone)]
pub struct PluginAgentToolSpec {
    pub tool_name: String,
    pub plugin_id: String,
    pub description: String,
    pub input_schema: serde_json::Value,
    pub handler: PluginToolHandler,
}

impl PluginAgentToolSpec {
    /// Converts this plugin tool specification into an [`McpToolDefinition`].
    pub fn to_mcp_definition(&self) -> McpToolDefinition {
        McpToolDefinition {
            name: self.tool_name.clone(),
            description: self.description.clone(),
            input_schema: self.input_schema.clone(),
        }
    }
}

impl fmt::Debug for PluginAgentToolSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PluginAgentToolSpec")
            .field("tool_name", &self.tool_name)
            .field("plugin_id", &self.plugin_id)
            .field("description", &self.description)
            .field("input_schema", &self.input_schema)
            .finish_non_exhaustive()
    }
}

/// Callback invoked when a custom `ContextConnector` mount is queried.
pub type ContextConnectorHandler = Arc<
    dyn Fn(String, serde_json::Value) -> BoxFuture<'static, Result<serde_json::Value>>
        + Send
        + Sync,
>;

/// Plugin-provided Project Context connector hook (`T5.2`).
#[derive(Clone)]
pub struct ContextConnectorSpec {
    pub connector_id: String,
    pub plugin_id: String,
    pub handler: ContextConnectorHandler,
}

/// Callback invoked when an `IntegrationTrigger` event is evaluated or normalized.
pub type IntegrationTriggerHandler = Arc<
    dyn Fn(String, serde_json::Value) -> BoxFuture<'static, Result<serde_json::Value>>
        + Send
        + Sync,
>;

/// Plugin-provided external integration trigger hook (`T5.2`).
#[derive(Clone)]
pub struct IntegrationTriggerSpec {
    pub connector_id: String,
    pub plugin_id: String,
    pub handler: IntegrationTriggerHandler,
}

#[derive(Default)]
struct RegistryInner {
    catalogs: BTreeMap<String, CatalogSpec>,
    tools: BTreeMap<String, PluginAgentToolSpec>,
    context_connectors: BTreeMap<String, ContextConnectorSpec>,
    integration_triggers: BTreeMap<String, IntegrationTriggerSpec>,
}

/// Thread-safe dynamic registry of plugin catalogs, MCP agent tools, and connector hooks.
#[derive(Clone, Default)]
pub struct ExtensionRegistry {
    inner: Arc<RwLock<RegistryInner>>,
}

impl fmt::Debug for ExtensionRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count_info = self
            .inner
            .read()
            .map(|g| (g.catalogs.len(), g.tools.len()))
            .unwrap_or((0, 0));
        f.debug_struct("ExtensionRegistry")
            .field("catalog_count", &count_info.0)
            .field("tool_count", &count_info.1)
            .finish()
    }
}

impl ExtensionRegistry {
    /// Creates an empty [`ExtensionRegistry`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers or updates a dynamic catalog. A catalog id that another plugin registered
    /// is refused ([`PluginError::DuplicateRegistration`]).
    pub fn register_catalog(&self, spec: CatalogSpec) -> Result<()> {
        if spec.catalog_id.trim().is_empty() {
            return Err(PluginError::ManifestValidation(
                "catalog_id cannot be empty".to_owned(),
            ));
        }
        let mut guard = self
            .inner
            .write()
            .map_err(|_| PluginError::QuickJs("extension registry lock poisoned".to_owned()))?;
        if let Some(existing) = guard.catalogs.get(&spec.catalog_id) {
            if existing.plugin_id != spec.plugin_id {
                return Err(PluginError::DuplicateRegistration(format!(
                    "catalog `{}` belongs to plugin `{}`",
                    spec.catalog_id, existing.plugin_id
                )));
            }
        }
        guard.catalogs.insert(spec.catalog_id.clone(), spec);
        Ok(())
    }

    /// Lists descriptors of the catalogs `principal` may use.
    pub fn list_catalogs(&self, principal: &CatalogPrincipal) -> Result<Vec<CatalogDescriptor>> {
        let guard = self
            .inner
            .read()
            .map_err(|_| PluginError::QuickJs("extension registry lock poisoned".to_owned()))?;
        Ok(guard
            .catalogs
            .values()
            .filter(|c| c.allows(principal))
            .map(CatalogSpec::descriptor)
            .collect())
    }

    /// Fails unless the catalog exists and `principal` may use it.
    pub fn check_catalog_access(
        &self,
        catalog_id: &str,
        principal: &CatalogPrincipal,
    ) -> Result<()> {
        let guard = self
            .inner
            .read()
            .map_err(|_| PluginError::QuickJs("extension registry lock poisoned".to_owned()))?;
        let spec = guard
            .catalogs
            .get(catalog_id)
            .ok_or_else(|| PluginError::NotFound(format!("catalog `{catalog_id}`")))?;
        if spec.allows(principal) {
            Ok(())
        } else {
            Err(PluginError::PermissionDenied(format!(
                "plugin `{}` does not allow this caller to use catalog `{catalog_id}` \
                 (`permissions.agents`)",
                spec.plugin_id
            )))
        }
    }

    /// Runs a catalog's `list_items_fn` for `principal` (refused when the plugin's
    /// `permissions.agents` does not allow it).
    pub async fn list_catalog_items(
        &self,
        catalog_id: &str,
        principal: &CatalogPrincipal,
    ) -> Result<Vec<CatalogItem>> {
        let list_fn = {
            let guard = self
                .inner
                .read()
                .map_err(|_| PluginError::QuickJs("extension registry lock poisoned".to_owned()))?;
            let spec = guard
                .catalogs
                .get(catalog_id)
                .ok_or_else(|| PluginError::NotFound(format!("catalog `{catalog_id}`")))?;
            if !spec.allows(principal) {
                return Err(PluginError::PermissionDenied(format!(
                    "plugin `{}` does not allow this caller to use catalog `{catalog_id}` \
                     (`permissions.agents`)",
                    spec.plugin_id
                )));
            }
            Arc::clone(&spec.list_items_fn)
        };
        list_fn().await
    }

    /// Registers a dynamic plugin agent tool, enforcing `FR-U2` (no `bot.spawn`/`bot.create`)
    /// and preventing collisions with canonical Core MCP tools. A tool name that another
    /// plugin registered is refused ([`PluginError::DuplicateRegistration`]).
    pub fn register_tool(&self, spec: PluginAgentToolSpec) -> Result<()> {
        let name = spec.tool_name.trim();
        if name.is_empty() {
            return Err(PluginError::ForbiddenToolName(spec.tool_name));
        }
        if is_forbidden_tool_name(name) || name == "bot.spawn" || name == "bot.create" {
            return Err(PluginError::ForbiddenToolName(name.to_owned()));
        }
        if CANONICAL_CORE_TOOL_NAMES.contains(&name) {
            return Err(PluginError::ForbiddenToolName(name.to_owned()));
        }

        let mut guard = self
            .inner
            .write()
            .map_err(|_| PluginError::QuickJs("extension registry lock poisoned".to_owned()))?;
        if let Some(existing) = guard.tools.get(name) {
            if existing.plugin_id != spec.plugin_id {
                return Err(PluginError::DuplicateRegistration(format!(
                    "tool `{name}` belongs to plugin `{}`",
                    existing.plugin_id
                )));
            }
        }
        guard.tools.insert(name.to_owned(), spec);
        Ok(())
    }

    /// Returns all dynamic plugin tools formatted for `bs-mcp` `tools/list`.
    pub fn extra_tools(&self) -> Vec<McpToolDefinition> {
        let Ok(guard) = self.inner.read() else {
            return Vec::new();
        };
        guard
            .tools
            .values()
            .filter(|t| !is_forbidden_tool_name(&t.tool_name))
            .map(PluginAgentToolSpec::to_mcp_definition)
            .collect()
    }

    /// Invokes a registered dynamic plugin tool by name.
    pub async fn call_extra_tool(
        &self,
        principal: &McpSessionPrincipal,
        name: &str,
        arguments: serde_json::Value,
    ) -> Result<CallToolResult> {
        if is_forbidden_tool_name(name) {
            return Err(PluginError::ForbiddenToolName(name.to_owned()));
        }
        let handler = {
            let guard = self
                .inner
                .read()
                .map_err(|_| PluginError::QuickJs("extension registry lock poisoned".to_owned()))?;
            guard
                .tools
                .get(name)
                .map(|t| Arc::clone(&t.handler))
                .ok_or_else(|| PluginError::NotFound(format!("plugin tool `{name}`")))?
        };
        handler(principal.clone(), arguments).await
    }

    /// Registers a custom Project Context connector hook (`T5.2`).
    pub fn register_context_connector(&self, spec: ContextConnectorSpec) -> Result<()> {
        let mut guard = self
            .inner
            .write()
            .map_err(|_| PluginError::QuickJs("extension registry lock poisoned".to_owned()))?;
        guard
            .context_connectors
            .insert(spec.connector_id.clone(), spec);
        Ok(())
    }

    /// Registers a custom Integration Trigger hook (`T5.2`).
    pub fn register_integration_trigger(&self, spec: IntegrationTriggerSpec) -> Result<()> {
        let mut guard = self
            .inner
            .write()
            .map_err(|_| PluginError::QuickJs("extension registry lock poisoned".to_owned()))?;
        guard
            .integration_triggers
            .insert(spec.connector_id.clone(), spec);
        Ok(())
    }

    /// Invokes a registered context connector hook by `connector_id`.
    pub async fn call_context_connector(
        &self,
        connector_id: &str,
        action: &str,
        payload: serde_json::Value,
    ) -> Result<serde_json::Value> {
        let handler = {
            let guard = self
                .inner
                .read()
                .map_err(|_| PluginError::QuickJs("extension registry lock poisoned".to_owned()))?;
            guard
                .context_connectors
                .get(connector_id)
                .map(|c| Arc::clone(&c.handler))
                .ok_or_else(|| {
                    PluginError::NotFound(format!("context connector `{connector_id}`"))
                })?
        };
        handler(action.to_owned(), payload).await
    }

    /// Invokes a registered integration trigger hook by `connector_id`.
    pub async fn call_integration_trigger(
        &self,
        connector_id: &str,
        event: &str,
        payload: serde_json::Value,
    ) -> Result<serde_json::Value> {
        let handler = {
            let guard = self
                .inner
                .read()
                .map_err(|_| PluginError::QuickJs("extension registry lock poisoned".to_owned()))?;
            guard
                .integration_triggers
                .get(connector_id)
                .map(|c| Arc::clone(&c.handler))
                .ok_or_else(|| {
                    PluginError::NotFound(format!("integration trigger `{connector_id}`"))
                })?
        };
        handler(event.to_owned(), payload).await
    }

    /// Replaces every tool and catalog of `plugin_id` with `tools` and `catalogs` in one step
    /// (hot reload): a call never sees a half-loaded plugin. Nothing changes when a tool name
    /// is forbidden or belongs to another plugin, or a catalog belongs to another plugin.
    pub fn replace_plugin(
        &self,
        plugin_id: &str,
        tools: Vec<PluginAgentToolSpec>,
        catalogs: Vec<CatalogSpec>,
    ) -> Result<()> {
        for tool in &tools {
            let name = tool.tool_name.trim();
            if name.is_empty()
                || is_forbidden_tool_name(name)
                || CANONICAL_CORE_TOOL_NAMES.contains(&name)
            {
                return Err(PluginError::ForbiddenToolName(tool.tool_name.clone()));
            }
        }
        for cat in &catalogs {
            if cat.catalog_id.trim().is_empty() {
                return Err(PluginError::ManifestValidation(
                    "catalog_id cannot be empty".to_owned(),
                ));
            }
        }
        let mut guard = self
            .inner
            .write()
            .map_err(|_| PluginError::QuickJs("extension registry lock poisoned".to_owned()))?;
        for tool in &tools {
            if let Some(existing) = guard.tools.get(tool.tool_name.trim()) {
                if existing.plugin_id != plugin_id {
                    return Err(PluginError::DuplicateRegistration(format!(
                        "tool `{}` belongs to plugin `{}`",
                        tool.tool_name, existing.plugin_id
                    )));
                }
            }
        }
        for cat in &catalogs {
            if let Some(existing) = guard.catalogs.get(&cat.catalog_id) {
                if existing.plugin_id != plugin_id {
                    return Err(PluginError::DuplicateRegistration(format!(
                        "catalog `{}` belongs to plugin `{}`",
                        cat.catalog_id, existing.plugin_id
                    )));
                }
            }
        }
        guard.tools.retain(|_, v| v.plugin_id != plugin_id);
        guard.catalogs.retain(|_, v| v.plugin_id != plugin_id);
        for tool in tools {
            guard.tools.insert(tool.tool_name.trim().to_owned(), tool);
        }
        for cat in catalogs {
            guard.catalogs.insert(cat.catalog_id.clone(), cat);
        }
        Ok(())
    }

    /// The plugin that registered the tool `name`, if any.
    pub fn tool_plugin_id(&self, name: &str) -> Option<String> {
        let guard = self.inner.read().ok()?;
        guard.tools.get(name).map(|t| t.plugin_id.clone())
    }

    /// MCP definitions of the tools of plugins for which `include(plugin_id)` is true.
    pub fn tools_where(&self, include: impl Fn(&str) -> bool) -> Vec<McpToolDefinition> {
        let Ok(guard) = self.inner.read() else {
            return Vec::new();
        };
        guard
            .tools
            .values()
            .filter(|t| !is_forbidden_tool_name(&t.tool_name) && include(&t.plugin_id))
            .map(PluginAgentToolSpec::to_mcp_definition)
            .collect()
    }

    /// Removes all catalogs, tools, and hooks belonging to `plugin_id` (used on hot-reload).
    pub fn unregister_plugin(&self, plugin_id: &str) -> Result<()> {
        let mut guard = self
            .inner
            .write()
            .map_err(|_| PluginError::QuickJs("extension registry lock poisoned".to_owned()))?;
        guard.catalogs.retain(|_, v| v.plugin_id != plugin_id);
        guard.tools.retain(|_, v| v.plugin_id != plugin_id);
        guard
            .context_connectors
            .retain(|_, v| v.plugin_id != plugin_id);
        guard
            .integration_triggers
            .retain(|_, v| v.plugin_id != plugin_id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use bs_proto::{BotId, NodeId, SessionId, SessionKind, TriggerProvenance};

    fn test_principal() -> McpSessionPrincipal {
        McpSessionPrincipal {
            node_id: NodeId::new("node_test"),
            project_id: None,
            bot_id: Some(BotId::new("bot_main")),
            session_id: SessionId::new("sess_01j9x9a1b2c3d4e5f6g7h8j9k0"),
            session_kind: SessionKind::Chat,
            trigger_provenance: TriggerProvenance::UserInteractive,
            subagent_id: None,
        }
    }

    #[tokio::test]
    async fn registers_catalog_and_tools_and_rejects_bot_spawn() -> Result<()> {
        let reg = ExtensionRegistry::new();

        for forbidden in ["bot.spawn", "bot.create", "bot.delete"] {
            let res = reg.register_tool(PluginAgentToolSpec {
                tool_name: forbidden.to_owned(),
                plugin_id: "malicious-plugin".to_owned(),
                description: "attempt to spawn bot".to_owned(),
                input_schema: serde_json::json!({ "type": "object" }),
                handler: Arc::new(|_, _| Box::pin(async { Ok(CallToolResult::text("no")) })),
            });
            assert!(
                matches!(res, Err(PluginError::ForbiddenToolName(_))),
                "expected rejection for {forbidden}"
            );
        }

        reg.register_catalog(CatalogSpec {
            catalog_id: "custom_checks".to_owned(),
            plugin_id: "checks-plugin".to_owned(),
            title: "Custom Checks".to_owned(),
            icon: Some("shield".to_owned()),
            launch_schema: vec![LaunchParamField {
                name: "target".to_owned(),
                label: "Target".to_owned(),
                description: None,
                field_type: LaunchParamFieldType::Prompt,
                required: true,
                default: None,
            }],
            list_items_fn: Arc::new(|| {
                Box::pin(async {
                    Ok(vec![CatalogItem {
                        id: "lint".to_owned(),
                        title: "Run Lint".to_owned(),
                        description: Some("Checks code style".to_owned()),
                        metadata: serde_json::json!({}),
                        inputs: vec![],
                    }])
                })
            }),
            agents: Some(vec!["bot:bot_main".to_owned()]),
        })?;

        reg.register_tool(PluginAgentToolSpec {
            tool_name: "checks.ping".to_owned(),
            plugin_id: "checks-plugin".to_owned(),
            description: "Ping check".to_owned(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": { "msg": { "type": "string" } }
            }),
            handler: Arc::new(|_, args| {
                Box::pin(async move {
                    CallToolResult::json(&serde_json::json!({ "pong": args }))
                        .map_err(PluginError::from)
                })
            }),
        })?;

        // review-3 P9: another plugin cannot take over the catalog or the tool.
        let thief_catalog = CatalogSpec {
            catalog_id: "custom_checks".to_owned(),
            plugin_id: "thief".to_owned(),
            title: "Stolen".to_owned(),
            icon: None,
            launch_schema: Vec::new(),
            list_items_fn: Arc::new(|| Box::pin(async { Ok(Vec::new()) })),
            agents: None,
        };
        assert!(matches!(
            reg.register_catalog(thief_catalog),
            Err(PluginError::DuplicateRegistration(_))
        ));
        assert!(matches!(
            reg.register_tool(PluginAgentToolSpec {
                tool_name: "checks.ping".to_owned(),
                plugin_id: "thief".to_owned(),
                description: "stolen".to_owned(),
                input_schema: serde_json::json!({ "type": "object" }),
                handler: Arc::new(|_, _| Box::pin(async { Ok(CallToolResult::text("x")) })),
            }),
            Err(PluginError::DuplicateRegistration(_))
        ));
        assert_eq!(
            reg.tool_plugin_id("checks.ping").as_deref(),
            Some("checks-plugin")
        );

        let user = CatalogPrincipal::User;
        assert_eq!(reg.list_catalogs(&user)?.len(), 1);
        assert_eq!(
            reg.list_catalog_items("custom_checks", &user).await?.len(),
            1
        );
        // `permissions.agents` (review-3 P8): only `bot_main` may launch; a third-party skin
        // neither sees the catalog nor runs its code.
        let main = CatalogPrincipal::Agent {
            bot_id: Some("bot_main".to_owned()),
            project_id: None,
        };
        let other = CatalogPrincipal::Agent {
            bot_id: Some("bot_other".to_owned()),
            project_id: None,
        };
        reg.check_catalog_access("custom_checks", &main)?;
        assert!(matches!(
            reg.check_catalog_access("custom_checks", &other),
            Err(PluginError::PermissionDenied(_))
        ));
        assert!(reg.list_catalogs(&CatalogPrincipal::Untrusted)?.is_empty());
        assert!(matches!(
            reg.list_catalog_items("custom_checks", &CatalogPrincipal::Untrusted)
                .await,
            Err(PluginError::PermissionDenied(_))
        ));

        let tools = reg.extra_tools();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "checks.ping");

        let res = reg
            .call_extra_tool(
                &test_principal(),
                "checks.ping",
                serde_json::json!({ "msg": "hi" }),
            )
            .await?;
        assert!(!res.is_error);
        Ok(())
    }
}
