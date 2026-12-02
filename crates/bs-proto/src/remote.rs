//! Pure wire-serializable remote node control, approval inbox, and catalog DTOs (`T9.1`–`T9.4`).

use crate::ids::{ChangeReqId, NodeId};
use serde::{Deserialize, Serialize};
use std::fmt;

/// Lifecycle lock state of an encrypted disk vault (`uninitialized` | `locked` | `unlocked`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VaultLockState {
    /// No `vault.enc` exists on disk yet; initialization with a passphrase must run first.
    Uninitialized,
    /// `vault.enc` exists on disk, and no master key or plaintext secrets are present in RAM.
    Locked,
    /// Master key and decrypted secrets are unlocked in zeroized RAM.
    Unlocked,
}

impl VaultLockState {
    /// Returns the canonical snake_case string representation.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Uninitialized => "uninitialized",
            Self::Locked => "locked",
            Self::Unlocked => "unlocked",
        }
    }
}

impl fmt::Display for VaultLockState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Summary status returned by a remote node for the Mobile/Desktop Nodes & Vault view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteNodeStatus {
    pub node_id: NodeId,
    pub vault_state: VaultLockState,
    pub active_session_count: usize,
    pub paused: bool,
    pub pending_approval_count: usize,
}

/// Pending `SEC-U1` self-update change request presented in the remote Approval Inbox.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemotePendingChangeRequest {
    pub req_id: ChangeReqId,
    pub target_package_id: String,
    pub rationale: String,
    pub diff_text: String,
    pub permission_delta: serde_json::Value,
    pub payload_sha256: String,
    pub created_at_ms: i64,
}

/// Untrusted `bot.toml` / `project.toml` configuration detected on a node (`SEC-U2`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteUntrustedConfig {
    pub config_path: String,
    pub sha256_hex: String,
    pub kind: String,
}

/// Pending `SUDO_ASKPASS` prompt awaiting user presence confirmation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteAskpassPrompt {
    pub prompt_id: String,
    pub command_summary: String,
    pub created_at_ms: i64,
}

/// Combined pending approvals payload fetched from a remote node (`T9.2`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemotePendingApprovalsBundle {
    pub node_id: NodeId,
    #[serde(default)]
    pub change_requests: Vec<RemotePendingChangeRequest>,
    #[serde(default)]
    pub untrusted_configs: Vec<RemoteUntrustedConfig>,
    #[serde(default)]
    pub askpass_prompts: Vec<RemoteAskpassPrompt>,
}

/// Control action sent by Mobile/Desktop to steer, cancel, or merge a live session (`T9.3`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RemoteSessionControlAction {
    Steer { message: String },
    Cancel,
    MergeWorktree,
}

/// Semantic UI primitive kind for typed catalog/workflow launcher inputs (`T5.2`, `T9.4`).
///
/// Mirrors `bs_plugins::LaunchParamFieldType` JSON representation without pulling in `bs-plugins`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RemoteLaunchParamFieldType {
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

/// Typed launch parameter descriptor rendered by Mobile/Desktop UIs (`T9.4`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteLaunchParamField {
    pub name: String,
    pub label: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(flatten)]
    pub field_type: RemoteLaunchParamFieldType,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub default: Option<serde_json::Value>,
}

/// Dynamic catalog entry returned by `CatalogListResp` (`T9.4`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteCatalogItem {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub metadata: serde_json::Value,
    #[serde(default)]
    pub inputs: Vec<RemoteLaunchParamField>,
}

/// Serializable metadata for a registered remote catalog (`T9.4`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteCatalogDescriptor {
    pub catalog_id: String,
    pub plugin_id: String,
    pub title: String,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub launch_schema: Vec<RemoteLaunchParamField>,
}

/// Combined catalog descriptor and current items returned over the peer RPC protocol (`T9.4`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteCatalogWithItems {
    pub descriptor: RemoteCatalogDescriptor,
    #[serde(default)]
    pub items: Vec<RemoteCatalogItem>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;

    #[test]
    fn remote_dtos_json_round_trip() -> Result<()> {
        let status = RemoteNodeStatus {
            node_id: NodeId::new("node_alpha"),
            vault_state: VaultLockState::Locked,
            active_session_count: 2,
            paused: false,
            pending_approval_count: 1,
        };
        let status_json = serde_json::to_string(&status)?;
        assert!(status_json.contains("\"locked\""));
        assert_eq!(
            serde_json::from_str::<RemoteNodeStatus>(&status_json)?,
            status
        );

        let action = RemoteSessionControlAction::Steer {
            message: "focus on auth tests".to_owned(),
        };
        let action_json = serde_json::to_string(&action)?;
        assert!(action_json.contains("\"kind\":\"steer\""));
        assert_eq!(
            serde_json::from_str::<RemoteSessionControlAction>(&action_json)?,
            action
        );

        let field = RemoteLaunchParamField {
            name: "env".to_owned(),
            label: "Environment".to_owned(),
            description: Some("Target env".to_owned()),
            field_type: RemoteLaunchParamFieldType::Select {
                options: vec!["staging".to_owned(), "prod".to_owned()],
            },
            required: true,
            default: Some(serde_json::json!("staging")),
        };
        let field_json = serde_json::to_string(&field)?;
        assert!(field_json.contains("\"kind\":\"select\""));
        assert_eq!(
            serde_json::from_str::<RemoteLaunchParamField>(&field_json)?,
            field
        );
        Ok(())
    }
}
