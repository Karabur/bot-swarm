//! Settings of the security layer: which extensions are on, and how sessions reach the network.
//!
//! The settings live in `state.db` (key [`SETTINGS_KEY`]). That file is on the core deny list,
//! so an agent cannot switch an extension on. Only the trusted Settings window and
//! `bot-swarm-daemon security` change them.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::contract::NetworkMode;

/// `sandbox_settings` key that holds [`SecuritySettings`] as JSON.
pub const SETTINGS_KEY: &str = "security_layer";

/// Hosts a session may reach in [`NetworkMode::Proxy`] before the user adds any.
///
/// The list covers the AI providers, the common code hosts and the common package registries.
/// It is a starting point: the user can change it in Settings.
pub const DEFAULT_EGRESS_ALLOWLIST: &[&str] = &[
    // AI providers
    "*.anthropic.com",
    "claude.ai",
    "*.claude.ai",
    "*.claude.com",
    "*.openai.com",
    "chatgpt.com",
    "*.chatgpt.com",
    "*.googleapis.com",
    "accounts.google.com",
    "*.x.ai",
    "grok.com",
    "*.grok.com",
    // Code hosts
    "github.com",
    "*.github.com",
    "*.githubusercontent.com",
    "gitlab.com",
    "*.gitlab.com",
    "bitbucket.org",
    "*.bitbucket.org",
    // Package registries
    "registry.npmjs.org",
    "*.yarnpkg.com",
    "pypi.org",
    "files.pythonhosted.org",
    "crates.io",
    "*.crates.io",
    "proxy.golang.org",
    "sum.golang.org",
    "rubygems.org",
    "repo.maven.apache.org",
    "repo1.maven.org",
];

/// Overrides for one Bot or one project.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeSettings {
    /// Extension switches. An extension that is not named follows the wider scope.
    #[serde(default)]
    pub extensions: BTreeMap<String, bool>,
    /// Network mode, or `None` to follow the wider scope.
    #[serde(default)]
    pub network_mode: Option<NetworkMode>,
}

impl ScopeSettings {
    /// Whether the scope overrides nothing.
    pub fn is_empty(&self) -> bool {
        self.extensions.is_empty() && self.network_mode.is_none()
    }
}

/// One of the user's own SSH keys that Bots may use through the user's agent.
///
/// The key stays in the user's agent. A Bot that uses it acts as the user on every host the
/// user then approves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkedSshKey {
    /// Fingerprint of the key (`SHA256:…`).
    pub fingerprint: String,
    /// The key's comment, for the user.
    #[serde(default)]
    pub label: String,
    /// `bot`, `project` or `global`.
    pub scope: String,
    /// Bot or project id. Empty for `global`.
    #[serde(default)]
    pub scope_id: String,
}

/// Settings of the security layer on one node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecuritySettings {
    /// Node-wide extension switches. An extension that is not named uses its own default.
    #[serde(default)]
    pub extensions: BTreeMap<String, bool>,
    /// Node-wide network mode.
    #[serde(default)]
    pub network_mode: NetworkMode,
    /// Hosts allowed in [`NetworkMode::Proxy`] without asking (`host`, `*.suffix`).
    #[serde(default = "default_allowlist")]
    pub egress_allowlist: Vec<String>,
    /// Ask the user before a Bot uses an SSH key on a host for the first time.
    #[serde(default = "yes")]
    pub ssh_host_approval: bool,
    /// Overrides per project id.
    #[serde(default)]
    pub projects: BTreeMap<String, ScopeSettings>,
    /// Overrides per Bot id.
    #[serde(default)]
    pub bots: BTreeMap<String, ScopeSettings>,
    /// Keys of the user's own agent that Bots may use.
    #[serde(default)]
    pub linked_ssh_keys: Vec<LinkedSshKey>,
}

fn yes() -> bool {
    true
}

fn default_allowlist() -> Vec<String> {
    DEFAULT_EGRESS_ALLOWLIST
        .iter()
        .map(|host| (*host).to_owned())
        .collect()
}

impl Default for SecuritySettings {
    fn default() -> Self {
        Self {
            extensions: BTreeMap::new(),
            network_mode: NetworkMode::default(),
            egress_allowlist: default_allowlist(),
            ssh_host_approval: true,
            projects: BTreeMap::new(),
            bots: BTreeMap::new(),
            linked_ssh_keys: Vec::new(),
        }
    }
}

impl SecuritySettings {
    /// Parses the stored JSON. Missing text gives the defaults.
    pub fn from_json(raw: Option<&str>) -> Result<Self, serde_json::Error> {
        match raw {
            Some(text) if !text.trim().is_empty() => serde_json::from_str(text),
            _ => Ok(Self::default()),
        }
    }

    /// Whether extension `id` is on for a session of `bot_id` in `project_id`.
    ///
    /// The Bot's switch wins over the project's switch, which wins over the node's switch.
    /// Without any switch, `default_enabled` (from the extension's manifest) decides.
    pub fn extension_enabled(
        &self,
        id: &str,
        default_enabled: bool,
        bot_id: Option<&str>,
        project_id: Option<&str>,
    ) -> bool {
        let bot = bot_id
            .and_then(|bot| self.bots.get(bot))
            .and_then(|scope| scope.extensions.get(id));
        let project = project_id
            .and_then(|project| self.projects.get(project))
            .and_then(|scope| scope.extensions.get(id));
        bot.or(project)
            .or_else(|| self.extensions.get(id))
            .copied()
            .unwrap_or(default_enabled)
    }

    /// The network mode for a session of `bot_id` in `project_id`.
    pub fn network_mode_for(&self, bot_id: Option<&str>, project_id: Option<&str>) -> NetworkMode {
        let bot = bot_id
            .and_then(|bot| self.bots.get(bot))
            .and_then(|scope| scope.network_mode);
        let project = project_id
            .and_then(|project| self.projects.get(project))
            .and_then(|scope| scope.network_mode);
        bot.or(project).unwrap_or(self.network_mode)
    }

    /// The user's keys that a session of `bot_id` in `project_id` may use.
    pub fn linked_ssh_keys_for(
        &self,
        bot_id: Option<&str>,
        project_id: Option<&str>,
    ) -> Vec<&LinkedSshKey> {
        self.linked_ssh_keys
            .iter()
            .filter(|key| match key.scope.as_str() {
                "global" => true,
                "bot" => bot_id == Some(key.scope_id.as_str()),
                "project" => project_id == Some(key.scope_id.as_str()),
                _ => false,
            })
            .collect()
    }

    /// Removes empty overrides and duplicate or blank allowlist entries.
    pub fn normalize(&mut self) {
        let mut links = std::collections::BTreeSet::new();
        self.linked_ssh_keys.retain(|key| {
            matches!(key.scope.as_str(), "bot" | "project" | "global")
                && key.fingerprint.starts_with("SHA256:")
                && links.insert((
                    key.fingerprint.clone(),
                    key.scope.clone(),
                    key.scope_id.clone(),
                ))
        });
        self.projects.retain(|_, scope| !scope.is_empty());
        self.bots.retain(|_, scope| !scope.is_empty());
        let mut seen = std::collections::BTreeSet::new();
        self.egress_allowlist = std::mem::take(&mut self.egress_allowlist)
            .into_iter()
            .map(|host| host.trim().to_ascii_lowercase())
            .filter(|host| !host.is_empty() && seen.insert(host.clone()))
            .collect();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_narrowest_switch_wins() {
        let mut settings = SecuritySettings::default();
        assert!(settings.extension_enabled("git", true, Some("b"), Some("p")));
        assert!(!settings.extension_enabled("docker", false, Some("b"), Some("p")));

        settings.extensions.insert("docker".to_owned(), true);
        assert!(settings.extension_enabled("docker", false, Some("b"), Some("p")));
        settings
            .projects
            .entry("p".to_owned())
            .or_default()
            .extensions
            .insert("docker".to_owned(), false);
        assert!(!settings.extension_enabled("docker", false, Some("b"), Some("p")));
        assert!(settings.extension_enabled("docker", false, Some("b"), Some("other")));
        settings
            .bots
            .entry("b".to_owned())
            .or_default()
            .extensions
            .insert("docker".to_owned(), true);
        assert!(settings.extension_enabled("docker", false, Some("b"), Some("p")));

        assert_eq!(
            settings.network_mode_for(Some("b"), Some("p")),
            NetworkMode::Open
        );
        settings
            .projects
            .entry("p".to_owned())
            .or_default()
            .network_mode = Some(NetworkMode::Proxy);
        assert_eq!(
            settings.network_mode_for(Some("b"), Some("p")),
            NetworkMode::Proxy
        );
        assert_eq!(
            settings.network_mode_for(Some("b"), None),
            NetworkMode::Open
        );
    }

    #[test]
    fn stored_json_round_trips_and_missing_fields_take_defaults() {
        let parsed =
            SecuritySettings::from_json(Some(r#"{"network_mode":"proxy"}"#)).expect("parse");
        assert_eq!(parsed.network_mode, NetworkMode::Proxy);
        assert!(parsed.ssh_host_approval);
        assert!(parsed.egress_allowlist.iter().any(|h| h == "github.com"));
        assert_eq!(
            SecuritySettings::from_json(None).expect("default"),
            SecuritySettings::default()
        );
        let mut messy = SecuritySettings {
            egress_allowlist: vec![" A.com ".into(), "a.com".into(), String::new()],
            ..SecuritySettings::default()
        };
        messy.bots.insert("b".into(), ScopeSettings::default());
        messy.normalize();
        assert_eq!(messy.egress_allowlist, vec!["a.com"]);
        assert!(messy.bots.is_empty());
    }
}
