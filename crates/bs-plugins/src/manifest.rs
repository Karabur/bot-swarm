//! Extension `manifest.toml` parser, validator, and permission delta calculator (`T5.1`, `FR-U13`, `NFR-S4`).

use crate::error::{PluginError, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Only supported plugin/skin manifest API version in v1.
pub const SUPPORTED_API_VERSION: u32 = 1;

/// Category of an extension package.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionKind {
    Skin,
    Plugin,
    Bundle,
    /// A plugin for the security layer. It says what a tool needs inside the sandbox. It is the
    /// most powerful package kind, so it is never switched on by import alone.
    #[serde(rename = "sandbox-extension", alias = "sandbox_extension")]
    SandboxExtension,
}

/// Optional desktop window behavior requested by a skin package.
///
/// Unknown keys are refused (as in every manifest table): a typo is an error, not a
/// silently dropped setting.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowConfig {
    #[serde(default)]
    pub transparent: bool,
    #[serde(default = "default_true")]
    pub decorations: bool,
    #[serde(default)]
    pub polygon_hit_test: bool,
    #[serde(default)]
    pub always_on_top: bool,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub min_width: Option<u32>,
    #[serde(default)]
    pub min_height: Option<u32>,
    #[serde(default)]
    pub title: Option<String>,
    /// Clicks on transparent pixels go to the window below (architecture §4.2). Same effect
    /// as `polygon_hit_test`: parsing turns that on too.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub click_through_transparent: bool,
    /// `[width, height]` of a new window. Parsing fills `width`/`height` from it; when they
    /// are also given they must be the same.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_size: Option<[u32; 2]>,
}

impl WindowConfig {
    /// Applies the aliases (`click_through_transparent`, `default_size`) and checks that they
    /// agree with the main fields.
    fn normalize(&mut self) -> Result<()> {
        if self.click_through_transparent {
            self.polygon_hit_test = true;
        }
        if let Some([w, h]) = self.default_size {
            if self.width.is_some_and(|x| x != w) || self.height.is_some_and(|x| x != h) {
                return Err(PluginError::ManifestValidation(format!(
                    "`window.default_size` [{w}, {h}] differs from `width`/`height`"
                )));
            }
            self.width = Some(w);
            self.height = Some(h);
        }
        Ok(())
    }
}

fn default_true() -> bool {
    true
}

/// Primitive type of a configurable setting field in `[settings]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingFieldType {
    String,
    Boolean,
    Number,
    Integer,
    Select,
}

/// Schema for one configurable setting declared under `[settings.<key>]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingFieldSchema {
    #[serde(rename = "type")]
    pub field_type: SettingFieldType,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub default: Option<serde_json::Value>,
    #[serde(default)]
    pub options: Vec<String>,
    #[serde(default)]
    pub required: bool,
}

/// Capability allowlists declared under `[permissions]`.
///
/// Unknown keys are refused: a misspelled permission must fail the import, not vanish from
/// the approval delta.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionPermissions {
    /// Allowed subprocess commands or patterns.
    #[serde(default)]
    pub exec: Vec<String>,
    /// Allowed outbound network domains (exact hostnames or `*.domain.tld` wildcards).
    #[serde(default)]
    pub net: Vec<String>,
    /// Allowed filesystem path scopes.
    #[serde(default)]
    pub fs: Vec<String>,
    /// Agent sessions that may call the MCP tools of this logic plugin. Each entry is `*`
    /// (every session), `bot:<bot_id>` or `project:<project_id>`. Empty: no session.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<String>,
    /// Bot secrets (names under Bot secrets in Access & Security) that this logic plugin may
    /// lease with `bs.secrets.lease(name)` during a tool call. The plugin gets a placeholder
    /// only; `bs.fetch` puts in the value for the hosts the secret allows.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<String>,
}

impl ExtensionPermissions {
    /// Returns `true` if the extension requests no `exec`, `net`, `fs`, agent or secret
    /// capabilities.
    pub fn is_empty(&self) -> bool {
        self.exec.is_empty()
            && self.net.is_empty()
            && self.fs.is_empty()
            && self.agents.is_empty()
            && self.secrets.is_empty()
    }

    /// Returns `true` if `permissions.secrets` lists the Bot secret `name`.
    pub fn allows_secret(&self, name: &str) -> bool {
        self.secrets.iter().any(|s| s.trim() == name)
    }

    /// Checks the form of every `permissions.secrets` entry (a Bot secret name: letters,
    /// digits, `_`, `-` and `.`, at most 64 characters).
    fn validate_secrets(&self) -> Result<()> {
        for name in &self.secrets {
            let ok = !name.is_empty()
                && name.len() <= 64
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
            if !ok {
                return Err(PluginError::ManifestValidation(format!(
                    "`permissions.secrets` entry `{name}` must be a Bot secret name (letters, \
                     digits, `_`, `-` and `.`, at most 64 characters)"
                )));
            }
        }
        Ok(())
    }

    /// Returns `true` if an agent session of `bot_id` (in `project_id`) may call the tools of
    /// this plugin (`permissions.agents`).
    pub fn allows_agent(&self, bot_id: Option<&str>, project_id: Option<&str>) -> bool {
        self.agents.iter().any(|entry| {
            let entry = entry.trim();
            if entry == "*" {
                return true;
            }
            if let Some(bot) = entry.strip_prefix("bot:") {
                return bot_id == Some(bot);
            }
            if let Some(project) = entry.strip_prefix("project:") {
                return project_id == Some(project);
            }
            false
        })
    }

    /// Checks the form of every `permissions.agents` entry.
    fn validate_agents(&self) -> Result<()> {
        for entry in &self.agents {
            let entry = entry.trim();
            let ok = entry == "*"
                || entry
                    .strip_prefix("bot:")
                    .or_else(|| entry.strip_prefix("project:"))
                    .is_some_and(|id| {
                        !id.is_empty()
                            && id
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                    });
            if !ok {
                return Err(PluginError::ManifestValidation(format!(
                    "`permissions.agents` entry `{entry}` must be `*`, `bot:<bot_id>` or \
                     `project:<project_id>`"
                )));
            }
        }
        Ok(())
    }

    /// Returns `true` if `host` is permitted by `self.net`.
    pub fn allows_domain(&self, host: &str) -> bool {
        let normalized_host = host.trim().trim_end_matches('.').to_ascii_lowercase();
        if normalized_host.is_empty() {
            return false;
        }
        self.net.iter().any(|pattern| {
            let pat = pattern.trim().trim_end_matches('.').to_ascii_lowercase();
            if pat.is_empty() {
                return false;
            }
            if pat == "*" {
                return true;
            }
            if let Some(suffix) = pat.strip_prefix("*.") {
                normalized_host == suffix || normalized_host.ends_with(&format!(".{suffix}"))
            } else {
                normalized_host == pat
            }
        })
    }
}

/// The most a sandbox extension may ever ask for (`[ceiling]`). The user approves it; the
/// security kernel refuses anything beyond it.
///
/// Path entries are an absolute path or one of `$WORKSPACE`, `$EXTENSION_DIR`,
/// `$DEVELOPER_DIR`, `$GIT_DIR`, `$BIN:<program>` (the folder of that program).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxCeilingSpec {
    /// Environment variables the extension may set.
    #[serde(default)]
    pub env: Vec<String>,
    /// Where it may grant read access.
    #[serde(default)]
    pub fs_read: Vec<String>,
    /// Where it may grant write access.
    #[serde(default)]
    pub fs_write: Vec<String>,
    /// Where it may add directories to `PATH`.
    #[serde(default)]
    pub path_prepend: Vec<String>,
    /// Broker primitives it may use: `http_injector`, `ssh_agent`, `socket_filter`.
    #[serde(default)]
    pub brokers: Vec<String>,
    /// Kinds of secret it may refer to, for example `vault:linear` (the extension secret
    /// `linear`), `github-token`, `ssh-key`.
    #[serde(default)]
    pub secrets: Vec<String>,
    /// Hosts it may route through the session gateway (`host` or `*.suffix`).
    #[serde(default)]
    pub http_hosts: Vec<String>,
    /// Hosts it may open in proxy network mode (`host`, `*.suffix` or `*`).
    #[serde(default)]
    pub net: Vec<String>,
    /// Host Unix sockets (absolute paths) that a broker of the extension may connect to.
    #[serde(default)]
    pub unix_sockets: Vec<String>,
}

impl SandboxCeilingSpec {
    /// One plain line per item of the ceiling, for the approval window.
    pub fn describe(&self) -> Vec<String> {
        let mut lines = Vec::new();
        let mut add = |what: &str, items: &[String]| {
            for item in items {
                lines.push(format!("{what}: {item}"));
            }
        };
        add("broker", &self.brokers);
        add("secret kind", &self.secrets);
        add("gateway host", &self.http_hosts);
        add("network host", &self.net);
        add("host socket", &self.unix_sockets);
        add("write files in", &self.fs_write);
        add("read files in", &self.fs_read);
        add("PATH entry in", &self.path_prepend);
        add("environment variable", &self.env);
        lines
    }
}

/// One host that a declarative sandbox extension routes through the session gateway.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxHttpRouteSpec {
    /// Host name or `*.suffix`.
    pub host: String,
    /// Secret kind whose credential the gateway adds (for example `vault:linear`). Without it
    /// the request is forwarded with no credential.
    #[serde(default)]
    pub secret: Option<String>,
    /// `bearer` (default), `token`, or `basic:<username>`.
    #[serde(default)]
    pub scheme: Option<String>,
    /// Accepted HTTP methods. Empty means every method.
    #[serde(default)]
    pub methods: Vec<String>,
    /// Accepted path prefixes. Empty means every path.
    #[serde(default)]
    pub path_prefixes: Vec<String>,
}

/// One filesystem rule of a declarative sandbox extension.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxFsRuleSpec {
    /// `read`, `write`, `deny_write` or `deny`.
    pub access: String,
    /// Absolute path. May start with `$WORKSPACE`, `$EXTENSION_DIR` or `$SESSION_TMP`.
    pub path: String,
}

/// What a sandbox extension contributes without a script (`[contribute]`).
///
/// Text values may use `$WORKSPACE`, `$EXTENSION_DIR`, `$SESSION_TMP`, `$GATEWAY_SOCKET` and
/// `${GATEWAY_URL:<host>}` (the URL that reaches `https://<host>/` through the gateway).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxContributeSpec {
    /// Environment variables for the agent. Never a secret.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Filesystem rules.
    #[serde(default)]
    pub fs: Vec<SandboxFsRuleSpec>,
    /// Hosts the session may reach in proxy network mode.
    #[serde(default)]
    pub net: Vec<String>,
    /// Hosts routed through the session gateway.
    #[serde(default)]
    pub http: Vec<SandboxHttpRouteSpec>,
    /// Text for the agent: what works and how.
    #[serde(default)]
    pub preamble: Option<String>,
    /// Text for the user: what the Bot can do through this extension.
    #[serde(default)]
    pub notice: Option<String>,
}

/// When a sandbox extension applies to a session (`[detect]`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxDetectSpec {
    /// Programs that must be installed. Their paths are also given to the script.
    #[serde(default)]
    pub binaries: Vec<String>,
}

/// Diff between two [`ExtensionPermissions`] highlighting newly added or removed capabilities.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionDelta {
    pub added_exec: Vec<String>,
    pub removed_exec: Vec<String>,
    pub added_net: Vec<String>,
    pub removed_net: Vec<String>,
    pub added_fs: Vec<String>,
    pub removed_fs: Vec<String>,
    /// New items in the ceiling of a sandbox extension, one plain line each.
    #[serde(default)]
    pub added_sandbox: Vec<String>,
    /// Items that left the ceiling of a sandbox extension.
    #[serde(default)]
    pub removed_sandbox: Vec<String>,
    /// New agent sessions that may call the plugin's tools (`permissions.agents`).
    #[serde(default)]
    pub added_agents: Vec<String>,
    /// Agent sessions that may no longer call the plugin's tools.
    #[serde(default)]
    pub removed_agents: Vec<String>,
    /// New Bot secrets the plugin may lease (`permissions.secrets`).
    #[serde(default)]
    pub added_secrets: Vec<String>,
    /// Bot secrets the plugin may no longer lease.
    #[serde(default)]
    pub removed_secrets: Vec<String>,
}

impl PermissionDelta {
    /// Computes the set difference from `old` to `new`.
    pub fn diff(old: &ExtensionPermissions, new: &ExtensionPermissions) -> Self {
        let (added_exec, removed_exec) = diff_lists(&old.exec, &new.exec);
        let (added_net, removed_net) = diff_lists(&old.net, &new.net);
        let (added_fs, removed_fs) = diff_lists(&old.fs, &new.fs);
        let (added_agents, removed_agents) = diff_lists(&old.agents, &new.agents);
        let (added_secrets, removed_secrets) = diff_lists(&old.secrets, &new.secrets);
        Self {
            added_exec,
            removed_exec,
            added_net,
            removed_net,
            added_fs,
            removed_fs,
            added_sandbox: Vec::new(),
            removed_sandbox: Vec::new(),
            added_agents,
            removed_agents,
            added_secrets,
            removed_secrets,
        }
    }

    /// Computes the difference between two manifests: the permissions, and for a sandbox
    /// extension also the ceiling. `old` is `None` for a new package.
    pub fn between(old: Option<&ExtensionManifest>, new: &ExtensionManifest) -> Self {
        let no_permissions = ExtensionPermissions::default();
        let mut delta = Self::diff(
            old.map(|m| &m.permissions).unwrap_or(&no_permissions),
            &new.permissions,
        );
        let describe = |manifest: Option<&ExtensionManifest>| -> Vec<String> {
            manifest
                .and_then(|m| m.ceiling.as_ref())
                .map(SandboxCeilingSpec::describe)
                .unwrap_or_default()
        };
        let (added, removed) = diff_lists(&describe(old), &describe(Some(new)));
        delta.added_sandbox = added;
        delta.removed_sandbox = removed;
        delta
    }

    /// Returns `true` if any new `exec`, `net`, `fs`, sandbox, agent or secret permission was
    /// added.
    pub fn has_additions(&self) -> bool {
        !self.added_exec.is_empty()
            || !self.added_net.is_empty()
            || !self.added_fs.is_empty()
            || !self.added_sandbox.is_empty()
            || !self.added_agents.is_empty()
            || !self.added_secrets.is_empty()
    }

    /// Returns `true` if permissions are identical between `old` and `new`.
    pub fn is_empty(&self) -> bool {
        !self.has_additions()
            && self.removed_exec.is_empty()
            && self.removed_net.is_empty()
            && self.removed_fs.is_empty()
            && self.removed_sandbox.is_empty()
            && self.removed_agents.is_empty()
            && self.removed_secrets.is_empty()
    }
}

fn diff_lists(old: &[String], new: &[String]) -> (Vec<String>, Vec<String>) {
    let old_set: BTreeSet<&str> = old.iter().map(String::as_str).collect();
    let new_set: BTreeSet<&str> = new.iter().map(String::as_str).collect();
    let added = new_set
        .difference(&old_set)
        .map(|s| (*s).to_owned())
        .collect();
    let removed = old_set
        .difference(&new_set)
        .map(|s| (*s).to_owned())
        .collect();
    (added, removed)
}

/// Canonical parsed representation of a package's `manifest.toml`.
///
/// Parsing is strict: an unknown key anywhere in the manifest is an error (review-3 P7).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionManifest {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    pub kind: ExtensionKind,
    pub version: semver::Version,
    pub api_version: u32,
    #[serde(default)]
    pub entry: Option<String>,
    #[serde(default)]
    pub base_upstream_rev: Option<String>,
    #[serde(default)]
    pub form_factors: Vec<String>,
    #[serde(default)]
    pub window: Option<WindowConfig>,
    #[serde(default)]
    pub settings: BTreeMap<String, SettingFieldSchema>,
    #[serde(default)]
    pub permissions: ExtensionPermissions,
    /// Sandbox extensions that must be on for this one to work (`sandbox-extension` only).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uses: Vec<String>,
    /// The most this sandbox extension may ask for (`sandbox-extension` only, required there).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ceiling: Option<SandboxCeilingSpec>,
    /// What this sandbox extension contributes without a script.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contribute: Option<SandboxContributeSpec>,
    /// When this sandbox extension applies to a session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detect: Option<SandboxDetectSpec>,
}

impl ExtensionManifest {
    /// Parses and validates a `manifest.toml` string.
    pub fn parse_toml(raw: &str) -> Result<Self> {
        let mut manifest: Self =
            toml::from_str(raw).map_err(|err| PluginError::ManifestParse(err.to_string()))?;
        if let Some(window) = manifest.window.as_mut() {
            window.normalize()?;
        }
        manifest.validate()?;
        Ok(manifest)
    }

    /// Reads, parses, and validates a `manifest.toml` file from disk.
    pub fn from_file(path: &Path) -> Result<Self> {
        let raw = std::fs::read_to_string(path)?;
        Self::parse_toml(&raw)
    }

    /// Serializes this manifest to pretty TOML.
    pub fn to_toml_string(&self) -> Result<String> {
        Ok(toml::to_string_pretty(self)?)
    }

    /// Validates `id`, `api_version`, and setting field constraints.
    pub fn validate(&self) -> Result<()> {
        validate_package_id(&self.id)?;
        if self.api_version != SUPPORTED_API_VERSION {
            return Err(PluginError::UnsupportedApiVersion {
                found: self.api_version,
                expected: SUPPORTED_API_VERSION,
            });
        }
        if let Some(entry) = &self.entry {
            if entry.trim().is_empty() || entry.contains("..") || entry.starts_with('/') {
                return Err(PluginError::ManifestValidation(format!(
                    "invalid entry path `{entry}`"
                )));
            }
        }
        self.permissions.validate_agents()?;
        self.permissions.validate_secrets()?;
        let sandbox_tables =
            self.ceiling.is_some() || self.contribute.is_some() || self.detect.is_some();
        if self.kind == ExtensionKind::SandboxExtension {
            if self.ceiling.is_none() {
                return Err(PluginError::ManifestValidation(
                    "a sandbox extension must declare a `[ceiling]`".to_owned(),
                ));
            }
        } else if sandbox_tables || !self.uses.is_empty() {
            return Err(PluginError::ManifestValidation(
                "`[ceiling]`, `[contribute]`, `[detect]` and `uses` are for packages of kind \
                 `sandbox-extension` only"
                    .to_owned(),
            ));
        }
        for (key, schema) in &self.settings {
            if key.trim().is_empty() {
                return Err(PluginError::ManifestValidation(
                    "setting key cannot be empty".to_owned(),
                ));
            }
            if schema.field_type == SettingFieldType::Select && schema.options.is_empty() {
                return Err(PluginError::ManifestValidation(format!(
                    "select setting `{key}` must declare at least one option"
                )));
            }
        }
        Ok(())
    }
}

/// Validates that a package ID is a safe filesystem/URL slug.
pub fn validate_package_id(id: &str) -> Result<()> {
    if id.is_empty() || id.len() > 128 {
        return Err(PluginError::ManifestValidation(
            "package id must be between 1 and 128 characters".to_owned(),
        ));
    }
    // A leading `.` is kept for staging directories next to packages.
    if id.starts_with('.') || id.contains("..") {
        return Err(PluginError::ManifestValidation(format!(
            "package id `{id}` cannot contain path traversal segments"
        )));
    }
    let valid = id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    if !valid {
        return Err(PluginError::ManifestValidation(format!(
            "package id `{id}` contains unsupported characters"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;

    /// review-3 P7: unknown keys fail the parse instead of being dropped.
    #[test]
    fn unknown_manifest_keys_are_refused() {
        let base = "id = \"p\"\nkind = \"plugin\"\nversion = \"1.0.0\"\napi_version = 1\n";
        assert!(ExtensionManifest::parse_toml(base).is_ok());
        for extra in [
            "entrypoint = \"plugin.ts\"\n",
            "[permissions]\nnetwork = [\"evil.com\"]\n",
            "[window]\ntransparnt = true\n",
            "[settings.a]\ntype = \"string\"\nlabl = \"A\"\n",
        ] {
            let raw = format!("{base}{extra}");
            assert!(
                matches!(
                    ExtensionManifest::parse_toml(&raw),
                    Err(PluginError::ManifestParse(_))
                ),
                "accepted: {raw}"
            );
        }
    }

    #[test]
    fn window_aliases_fill_the_main_fields() -> Result<()> {
        let raw = "id = \"s\"\nkind = \"skin\"\nversion = \"1.0.0\"\napi_version = 1\n\
                   [window]\nclick_through_transparent = true\ndefault_size = [300, 360]\n";
        let window = ExtensionManifest::parse_toml(raw)?
            .window
            .ok_or_else(|| anyhow::anyhow!("no window"))?;
        assert!(window.polygon_hit_test);
        assert_eq!((window.width, window.height), (Some(300), Some(360)));
        let clash = raw.replace("default_size", "width = 1\ndefault_size");
        assert!(ExtensionManifest::parse_toml(&clash).is_err());
        Ok(())
    }

    /// Every bundled manifest parses under the strict rules, and lives in a directory that
    /// will be named by its id once installed.
    #[test]
    fn every_bundled_manifest_parses_strictly() -> Result<()> {
        let bundled =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/bundled");
        let mut seen = 0;
        for entry in std::fs::read_dir(&bundled)? {
            let path = entry?.path().join("manifest.toml");
            if path.is_file() {
                ExtensionManifest::from_file(&path)
                    .map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
                seen += 1;
            }
        }
        assert!(seen >= 4, "found {seen} bundled manifests");
        Ok(())
    }

    #[test]
    fn parse_valid_manifest_and_diff_permissions() -> Result<()> {
        let raw = r#"
id = "custom-checks"
name = "Custom Checks"
kind = "plugin"
version = "1.2.3"
api_version = 1
entry = "plugin.ts"
base_upstream_rev = "sha256:abcdef0123"
form_factors = ["desktop", "headless"]

[window]
transparent = true
decorations = false
polygon_hit_test = true
width = 800
height = 600

[settings.poll_interval]
type = "integer"
label = "Poll Interval"
default = 30

[settings.mode]
type = "select"
options = ["fast", "strict"]
default = "strict"

[permissions]
exec = ["cargo"]
net = ["api.github.com", "*.linear.app"]
fs = ["./"]
"#;
        let manifest = ExtensionManifest::parse_toml(raw)?;
        assert_eq!(manifest.id, "custom-checks");
        assert_eq!(manifest.kind, ExtensionKind::Plugin);
        assert_eq!(manifest.version, semver::Version::new(1, 2, 3));
        assert_eq!(manifest.api_version, 1);
        assert_eq!(manifest.form_factors, vec!["desktop", "headless"]);
        assert!(manifest.window.as_ref().is_some_and(|w| w.polygon_hit_test));
        assert_eq!(manifest.settings.len(), 2);
        assert!(manifest.permissions.allows_domain("api.github.com"));
        assert!(manifest.permissions.allows_domain("API.LINEAR.APP"));
        assert!(manifest.permissions.allows_domain("linear.app"));
        assert!(!manifest.permissions.allows_domain("evil.com"));

        let new_perms = ExtensionPermissions {
            exec: vec!["cargo".to_owned(), "npm".to_owned()],
            net: vec!["api.github.com".to_owned(), "api.openai.com".to_owned()],
            fs: vec![],
            agents: vec!["bot:bot_main".to_owned()],
            secrets: vec!["linear".to_owned()],
        };
        let delta = PermissionDelta::diff(&manifest.permissions, &new_perms);
        assert!(delta.has_additions());
        assert_eq!(delta.added_exec, vec!["npm"]);
        assert_eq!(delta.added_net, vec!["api.openai.com"]);
        assert_eq!(delta.removed_net, vec!["*.linear.app"]);
        assert_eq!(delta.removed_fs, vec!["./"]);
        assert_eq!(delta.added_agents, vec!["bot:bot_main"]);
        assert_eq!(delta.added_secrets, vec!["linear"]);
        let back = PermissionDelta::diff(&new_perms, &manifest.permissions);
        assert_eq!(back.removed_secrets, vec!["linear"]);
        assert!(new_perms.allows_secret("linear"));
        assert!(!new_perms.allows_secret("stripe"));
        assert!(new_perms.allows_agent(Some("bot_main"), None));
        assert!(!new_perms.allows_agent(Some("bot_other"), None));
        assert!(!manifest.permissions.allows_agent(Some("bot_main"), None));
        Ok(())
    }

    #[test]
    fn agents_permission_entries_are_checked() {
        let with = |agents: &str| {
            ExtensionManifest::parse_toml(&format!(
                "id = \"p\"\nkind = \"plugin\"\nversion = \"0.1.0\"\napi_version = 1\n\
                 [permissions]\nagents = [{agents}]\n"
            ))
        };
        assert!(with(r#""*", "bot:bot_main", "project:proj_acme""#).is_ok());
        assert!(with(r#""bot:""#).is_err());
        assert!(with(r#""everyone""#).is_err());
        assert!(with(r#""bot:../x""#).is_err());
        let all = ExtensionPermissions {
            agents: vec!["project:proj_acme".to_owned()],
            ..Default::default()
        };
        assert!(all.allows_agent(None, Some("proj_acme")));
        assert!(!all.allows_agent(Some("bot_main"), None));
    }

    #[test]
    fn secrets_permission_entries_are_checked() {
        let with = |secrets: &str| {
            ExtensionManifest::parse_toml(&format!(
                "id = \"p\"\nkind = \"plugin\"\nversion = \"0.1.0\"\napi_version = 1\n\
                 [permissions]\nsecrets = [{secrets}]\n"
            ))
        };
        let ok = with(r#""linear", "stripe_prod", "api-key.v2""#);
        assert!(ok.is_ok_and(|m| m.permissions.allows_secret("stripe_prod")));
        assert!(with(r#""""#).is_err());
        assert!(with(r#""bot.linear/../x""#).is_err());
        assert!(with(r#""has space""#).is_err());
    }

    #[test]
    fn reject_unsupported_api_version() {
        let raw = r#"
id = "future-plugin"
kind = "plugin"
version = "0.1.0"
api_version = 99
"#;
        let err = ExtensionManifest::parse_toml(raw);
        assert!(matches!(
            err,
            Err(PluginError::UnsupportedApiVersion {
                found: 99,
                expected: 1
            })
        ));
    }
}
