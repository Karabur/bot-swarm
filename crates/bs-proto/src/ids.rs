//! Canonical identifier newtypes used across Rust and JSON boundaries.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;
use thiserror::Error;
use ulid::Ulid;

/// Error returned when parsing a canonical identifier from a string.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum IdParseError {
    /// The input string was empty or whitespace-only.
    #[error("identifier cannot be empty")]
    Empty,
}

macro_rules! define_id {
    ($name:ident, $doc:expr) => {
        #[doc = $doc]
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            /// Wraps an existing identifier string without modifying it.
            pub fn new(id: impl Into<String>) -> Self {
                Self(id.into())
            }

            /// Returns the underlying identifier string slice.
            pub fn as_str(&self) -> &str {
                &self.0
            }

            /// Consumes the wrapper and returns the inner `String`.
            pub fn into_inner(self) -> String {
                self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl FromStr for $name {
            type Err = IdParseError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                if s.trim().is_empty() {
                    return Err(IdParseError::Empty);
                }
                Ok(Self(s.to_owned()))
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        impl From<String> for $name {
            fn from(value: String) -> Self {
                Self(value)
            }
        }

        impl From<&str> for $name {
            fn from(value: &str) -> Self {
                Self(value.to_owned())
            }
        }
    };
}

define_id!(
    NodeId,
    "Unique identifier for a Bot Swarm node (`node_<ulid_or_slug>`)."
);
define_id!(
    ProjectId,
    "Logical project identifier shared across federated nodes (`proj_<slug_or_ulid>`)."
);
define_id!(
    BotId,
    "Identifier for a persistent Bot (`bot_<slug>`), scoped by `(Option<ProjectId>, BotId)`."
);
define_id!(
    SessionId,
    "Sortable ULID identifier for a typed session (`sess_<ulid>`)."
);
define_id!(
    SubagentId,
    "Sortable ULID identifier for an ad-hoc subagent (`sub_<ulid>`)."
);
define_id!(
    WorkflowRunId,
    "Sortable ULID identifier for a deterministic workflow run (`wfr_<ulid>`)."
);
define_id!(
    ChangeReqId,
    "Sortable ULID identifier for a deterministic self-update change request (`chg_<ulid>`)."
);
define_id!(
    SecretLeaseId,
    "Ephemeral session-scoped secret placeholder (`{{BS_SECRET:<secret_name>:<token>}}`)."
);
define_id!(
    BrowserProfileId,
    "Identifier for a persistent sandboxed browser profile (`prof_bot_<bot>`, `prof_proj_<proj>`, `prof_bp_<bot>_<proj>`, or `prof_eph_<sess>`)."
);

fn format_ulid_id(prefix: &str) -> String {
    let ulid = Ulid::new().to_string().to_lowercase();
    format!("{prefix}_{ulid}")
}

impl NodeId {
    /// Generates a new lowercase ULID-backed node identifier (`node_<ulid>`).
    pub fn new_ulid() -> Self {
        Self(format_ulid_id("node"))
    }
}

impl ProjectId {
    /// Generates a new lowercase ULID-backed project identifier (`proj_<ulid>`).
    pub fn new_ulid() -> Self {
        Self(format_ulid_id("proj"))
    }
}

impl SessionId {
    /// Generates a new lowercase ULID-backed session identifier (`sess_<ulid>`).
    pub fn new_ulid() -> Self {
        Self(format_ulid_id("sess"))
    }
}

impl SubagentId {
    /// Generates a new lowercase ULID-backed subagent identifier (`sub_<ulid>`).
    pub fn new_ulid() -> Self {
        Self(format_ulid_id("sub"))
    }
}

impl WorkflowRunId {
    /// Generates a new lowercase ULID-backed workflow run identifier (`wfr_<ulid>`).
    pub fn new_ulid() -> Self {
        Self(format_ulid_id("wfr"))
    }
}

impl ChangeReqId {
    /// Generates a new lowercase ULID-backed change request identifier (`chg_<ulid>`).
    pub fn new_ulid() -> Self {
        Self(format_ulid_id("chg"))
    }
}

impl SecretLeaseId {
    /// Formats a session-scoped secret placeholder (`{{BS_SECRET:<secret_name>:<token>}}`).
    pub fn format_placeholder(secret_name: &str, token: &str) -> Self {
        Self(format!("{{{{BS_SECRET:{secret_name}:{token}}}}}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;

    #[test]
    fn ulid_helpers_produce_lowercase_prefixed_ids() {
        let checks = [
            (NodeId::new_ulid().into_inner(), "node_"),
            (ProjectId::new_ulid().into_inner(), "proj_"),
            (SessionId::new_ulid().into_inner(), "sess_"),
            (SubagentId::new_ulid().into_inner(), "sub_"),
            (WorkflowRunId::new_ulid().into_inner(), "wfr_"),
            (ChangeReqId::new_ulid().into_inner(), "chg_"),
        ];

        for (id, prefix) in checks {
            assert!(id.starts_with(prefix), "{id} missing prefix {prefix}");
            let suffix = &id[prefix.len()..];
            assert_eq!(suffix.len(), 26, "ULID suffix should be 26 chars: {id}");
            assert_eq!(
                suffix,
                suffix.to_lowercase(),
                "ULID must be lowercase: {id}"
            );
            assert!(Ulid::from_string(suffix).is_ok(), "valid ULID suffix: {id}");
        }
    }

    #[test]
    fn secret_lease_placeholder_format() {
        let lease = SecretLeaseId::format_placeholder("linear", "8f2a1c");
        assert_eq!(lease.as_str(), "{{BS_SECRET:linear:8f2a1c}}");
        assert_eq!(lease.to_string(), "{{BS_SECRET:linear:8f2a1c}}");
    }

    #[test]
    fn from_str_and_serde_round_trip() -> Result<()> {
        let bot: BotId = "bot_main".parse()?;
        assert_eq!(bot.as_str(), "bot_main");
        let json = serde_json::to_string(&bot)?;
        assert_eq!(json, "\"bot_main\"");
        let parsed: BotId = serde_json::from_str(&json)?;
        assert_eq!(parsed, bot);

        assert_eq!("   ".parse::<NodeId>(), Err(IdParseError::Empty));
        assert_eq!("".parse::<SessionId>(), Err(IdParseError::Empty));
        Ok(())
    }
}
