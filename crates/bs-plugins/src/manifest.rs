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
}

/// Optional desktop window behavior requested by a skin package.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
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
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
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
}

impl ExtensionPermissions {
    /// Returns `true` if the extension requests no `exec`, `net`, or `fs` capabilities.
    pub fn is_empty(&self) -> bool {
        self.exec.is_empty() && self.net.is_empty() && self.fs.is_empty()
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

/// Diff between two [`ExtensionPermissions`] highlighting newly added or removed capabilities.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionDelta {
    pub added_exec: Vec<String>,
    pub removed_exec: Vec<String>,
    pub added_net: Vec<String>,
    pub removed_net: Vec<String>,
    pub added_fs: Vec<String>,
    pub removed_fs: Vec<String>,
}

impl PermissionDelta {
    /// Computes the set difference from `old` to `new`.
    pub fn diff(old: &ExtensionPermissions, new: &ExtensionPermissions) -> Self {
        let (added_exec, removed_exec) = diff_lists(&old.exec, &new.exec);
        let (added_net, removed_net) = diff_lists(&old.net, &new.net);
        let (added_fs, removed_fs) = diff_lists(&old.fs, &new.fs);
        Self {
            added_exec,
            removed_exec,
            added_net,
            removed_net,
            added_fs,
            removed_fs,
        }
    }

    /// Returns `true` if any new `exec`, `net`, or `fs` permission was added.
    pub fn has_additions(&self) -> bool {
        !self.added_exec.is_empty() || !self.added_net.is_empty() || !self.added_fs.is_empty()
    }

    /// Returns `true` if permissions are identical between `old` and `new`.
    pub fn is_empty(&self) -> bool {
        !self.has_additions()
            && self.removed_exec.is_empty()
            && self.removed_net.is_empty()
            && self.removed_fs.is_empty()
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
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
}

impl ExtensionManifest {
    /// Parses and validates a `manifest.toml` string.
    pub fn parse_toml(raw: &str) -> Result<Self> {
        let manifest: Self =
            toml::from_str(raw).map_err(|err| PluginError::ManifestParse(err.to_string()))?;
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
    if id == "." || id == ".." || id.contains("..") {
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
        };
        let delta = PermissionDelta::diff(&manifest.permissions, &new_perms);
        assert!(delta.has_additions());
        assert_eq!(delta.added_exec, vec!["npm"]);
        assert_eq!(delta.added_net, vec!["api.openai.com"]);
        assert_eq!(delta.removed_net, vec!["*.linear.app"]);
        assert_eq!(delta.removed_fs, vec!["./"]);
        Ok(())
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
