//! Access grants: what the user allowed beyond the base profile and the extensions.
//!
//! A grant is an [`AccessRequest`] that the user approved, with a scope. The kernel reads the
//! grants of a session when it builds the plan. A grant can never open an entry of the deny
//! list: the kernel drops such a grant and says so.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::contract::{host_matches, AccessRequest};

/// How far a grant reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrantScope {
    /// One use. Nothing is stored.
    Once,
    /// This session.
    Session,
    /// Every session of this Bot.
    Bot,
    /// Every session in this project.
    Project,
    /// Every session on this node.
    Global,
}

impl GrantScope {
    /// Stable name (the value stored in `access_grants.scope_kind`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Once => "once",
            Self::Session => "session",
            Self::Bot => "bot",
            Self::Project => "project",
            Self::Global => "global",
        }
    }

    /// Parses [`GrantScope::as_str`].
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "once" => Some(Self::Once),
            "session" => Some(Self::Session),
            "bot" => Some(Self::Bot),
            "project" => Some(Self::Project),
            "global" => Some(Self::Global),
            _ => None,
        }
    }
}

/// One approved access.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grant {
    /// What is allowed.
    pub what: AccessRequest,
    /// How far it reaches.
    pub scope: GrantScope,
}

/// Normalises a path for comparison: no trailing slash, no `.` parts. It does not touch the
/// file system, so the same text always gives the same key.
fn normal_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            std::path::Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Canonical key of a request. Two requests for the same thing have the same key.
pub fn grant_key(request: &AccessRequest) -> String {
    match request {
        AccessRequest::Path { path, write } => format!(
            "path:{}:{}",
            if *write { "rw" } else { "r" },
            normal_path(path).display()
        ),
        AccessRequest::NetworkHost { host, port } => match port {
            Some(port) => format!("net:{}:{port}", host.trim().to_ascii_lowercase()),
            None => format!("net:{}", host.trim().to_ascii_lowercase()),
        },
        AccessRequest::SshHost {
            host_key_fingerprint,
            ..
        } => format!("ssh:{host_key_fingerprint}"),
        AccessRequest::Extension { extension_id, what } => {
            format!("ext:{extension_id}:{what}")
        }
    }
}

/// One plain sentence that says what a request asks for. Core writes it; no text of the agent
/// goes into it except the path, host or extension text itself.
pub fn describe_request(request: &AccessRequest) -> String {
    match request {
        AccessRequest::Path { path, write: true } => {
            format!("Read and change files in {}", path.display())
        }
        AccessRequest::Path { path, write: false } => {
            format!("Read files in {}", path.display())
        }
        AccessRequest::NetworkHost {
            host,
            port: Some(port),
        } => format!("Connect to {host} on port {port}"),
        AccessRequest::NetworkHost { host, port: None } => format!("Connect to {host}"),
        AccessRequest::SshHost {
            host_key_fingerprint,
            host_name: Some(name),
        } => format!("Use its SSH keys on {name} (host key {host_key_fingerprint})"),
        AccessRequest::SshHost {
            host_key_fingerprint,
            host_name: None,
        } => format!(
            "Use its SSH keys on a host that Bot Swarm does not know (host key \
             {host_key_fingerprint})"
        ),
        AccessRequest::Extension { extension_id, what } => {
            format!("{what} (asked through the extension {extension_id})")
        }
    }
}

/// Whether grant `granted` covers request `wanted`.
pub fn covers(granted: &AccessRequest, wanted: &AccessRequest) -> bool {
    match (granted, wanted) {
        (
            AccessRequest::Path {
                path: granted_path,
                write: granted_write,
            },
            AccessRequest::Path { path, write },
        ) => {
            normal_path(path).starts_with(normal_path(granted_path)) && (*granted_write || !*write)
        }
        (
            AccessRequest::NetworkHost {
                host: granted_host,
                port: granted_port,
            },
            AccessRequest::NetworkHost { host, port },
        ) => host_matches(granted_host, host) && (granted_port.is_none() || granted_port == port),
        (
            AccessRequest::SshHost {
                host_key_fingerprint: granted_key,
                ..
            },
            AccessRequest::SshHost {
                host_key_fingerprint,
                ..
            },
        ) => granted_key == host_key_fingerprint,
        (
            AccessRequest::Extension {
                extension_id: granted_id,
                what: granted_what,
            },
            AccessRequest::Extension { extension_id, what },
        ) => granted_id == extension_id && granted_what == what,
        _ => false,
    }
}

/// The grants that apply to one session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GrantSet {
    grants: Vec<Grant>,
}

impl GrantSet {
    /// Creates a set from the grants of one session.
    pub fn new(grants: Vec<Grant>) -> Self {
        Self { grants }
    }

    /// Every grant.
    pub fn iter(&self) -> impl Iterator<Item = &Grant> {
        self.grants.iter()
    }

    /// Whether the set has no grant.
    pub fn is_empty(&self) -> bool {
        self.grants.is_empty()
    }

    /// Whether some grant covers `wanted`.
    pub fn allows(&self, wanted: &AccessRequest) -> bool {
        self.grants.iter().any(|grant| covers(&grant.what, wanted))
    }

    /// Granted folders as `(path, write)`.
    pub fn paths(&self) -> Vec<(PathBuf, bool)> {
        self.grants
            .iter()
            .filter_map(|grant| match &grant.what {
                AccessRequest::Path { path, write } => Some((path.clone(), *write)),
                _ => None,
            })
            .collect()
    }

    /// Approved extension requests, as the `what` texts per extension identifier.
    pub fn extension_requests(&self) -> std::collections::BTreeMap<String, Vec<String>> {
        let mut by_extension: std::collections::BTreeMap<String, Vec<String>> = Default::default();
        for grant in &self.grants {
            if let AccessRequest::Extension { extension_id, what } = &grant.what {
                by_extension
                    .entry(extension_id.clone())
                    .or_default()
                    .push(what.clone());
            }
        }
        by_extension
    }

    /// Granted network hosts as `(host pattern, port)`.
    pub fn hosts(&self) -> Vec<(String, Option<u16>)> {
        self.grants
            .iter()
            .filter_map(|grant| match &grant.what {
                AccessRequest::NetworkHost { host, port } => Some((host.clone(), *port)),
                _ => None,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(p: &str, write: bool) -> AccessRequest {
        AccessRequest::Path {
            path: PathBuf::from(p),
            write,
        }
    }

    fn host(h: &str, port: Option<u16>) -> AccessRequest {
        AccessRequest::NetworkHost {
            host: h.to_owned(),
            port,
        }
    }

    #[test]
    fn a_grant_covers_what_lies_inside_it_and_nothing_more() {
        // A folder covers its children. Read does not cover write.
        assert!(covers(&path("/data", false), &path("/data/a/b", false)));
        assert!(!covers(&path("/data", false), &path("/data/a", true)));
        assert!(covers(&path("/data/", true), &path("/data/a", false)));
        assert!(!covers(&path("/data", true), &path("/database", false)));
        assert!(!covers(&path("/data/a", true), &path("/data", false)));

        // A host pattern covers its sub-domains. A port limit holds.
        assert!(covers(
            &host("*.example.com", None),
            &host("api.example.com", Some(443))
        ));
        assert!(!covers(
            &host("*.example.com", None),
            &host("example.com", None)
        ));
        assert!(covers(
            &host("Example.com", Some(22)),
            &host("example.com", Some(22))
        ));
        assert!(!covers(
            &host("example.com", Some(22)),
            &host("example.com", Some(443))
        ));
        assert!(!covers(
            &host("example.com", None),
            &path("/example.com", false)
        ));
    }

    #[test]
    fn keys_are_stable_for_the_same_request() {
        assert_eq!(grant_key(&path("/data/./x/", true)), "path:rw:/data/x");
        assert_eq!(grant_key(&path("/data/x", false)), "path:r:/data/x");
        assert_eq!(
            grant_key(&host(" API.Example.com ", None)),
            "net:api.example.com"
        );
        assert_eq!(grant_key(&host("a.b", Some(22))), "net:a.b:22");
        let set = GrantSet::new(vec![Grant {
            what: path("/data", true),
            scope: GrantScope::Bot,
        }]);
        assert!(set.allows(&path("/data/sub", true)));
        assert!(!set.allows(&path("/other", false)));
        assert_eq!(set.paths(), vec![(PathBuf::from("/data"), true)]);
        assert_eq!(GrantScope::parse("project"), Some(GrantScope::Project));
        assert_eq!(GrantScope::parse("everyone"), None);
    }
}
