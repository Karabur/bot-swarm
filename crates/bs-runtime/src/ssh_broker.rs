//! Starts the SSH agent of one CLI turn and decides each use of a key.
//!
//! The session talks to a proxy ([`bs_vault::SshAgentProxy`]). Behind it runs a private stock
//! `ssh-agent` with the Bot Swarm-owned keys of the session, and, for keys the user linked,
//! the user's own agent. The proxy knows which host each signature is for. This module answers
//! its question "may this session use this key on this host?": by a stored grant, or by asking
//! the user. Every answer goes to the audit log.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use bs_security::{AccessRequest, SecretRef};
use bs_storage::{NewAuditLog, StorageDb};
use bs_vault::{
    ssh_fingerprint, SshAgentBroker, SshAgentProxy, SshAgentProxyConfig, SshSignAttempt,
    SshSignAuthorizer, SshSignFuture,
};

use crate::access::{request_access, AccessOutcome, AccessSubject, SOURCE_SSH_AGENT};
use crate::runtime::RuntimeShared;
use crate::sandbox_policy::SandboxPolicyPaths;
use crate::session_security::TurnGuard;

/// Audit `action_kind`: a session used (or was refused) an SSH key on a host.
pub const AUDIT_SSH_KEY_USE: &str = "ssh_key.use";

/// Name prefix of a secret reference that stands for a key in the user's own agent. The rest
/// of the name is the key's fingerprint.
pub const USER_SSH_KEY_PREFIX: &str = "host.ssh-agent.";

/// How long the agent holds a sign request while the user decides about a new host.
const HOST_APPROVAL_WAIT: Duration = Duration::from_secs(90);

/// Published host key fingerprints of the large git hosts, so that the user sees a name and
/// not only a fingerprint. A wrong entry here could only fail to match; it cannot make
/// another host look like one of these.
const WELL_KNOWN_HOST_KEYS: &[(&str, &str)] = &[
    (
        "SHA256:+DiY3wvvV6TuJJhbpZisF/zLDA0zPMSvHdkr4UvCOqU",
        "github.com",
    ),
    (
        "SHA256:p2QAMXNIC1TJYWeIOttrVc98/R1BUFWu3/LiyKgUfQM",
        "github.com",
    ),
    (
        "SHA256:uNiVztksCsDhcc0u9e8BujQXVUpKZIDTMczCvj3tD2s",
        "github.com",
    ),
    (
        "SHA256:eUXGGm1YGsMAS7vkcx6JOJdOGHPem5gQp4taiCfCLB8",
        "gitlab.com",
    ),
    (
        "SHA256:HbW3g8zUjNSksFbqTiUWPWg2Bq1x8xdGUrliXFzSnUw",
        "gitlab.com",
    ),
    (
        "SHA256:ROQFvPThGrW4RuWLoL9tq9I9zJ42fK4XywyRtbOz/EQ",
        "gitlab.com",
    ),
];

/// Host names by host key fingerprint, from a `known_hosts` text. Hashed entries have no
/// readable name and are skipped.
pub(crate) fn known_host_names(known_hosts: &str) -> HashMap<String, String> {
    let mut names = HashMap::new();
    for line in known_hosts.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('@') {
            continue;
        }
        let mut fields = line.split_whitespace();
        let (Some(hosts), Some(_key_type), Some(key)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if hosts.starts_with('|') {
            continue;
        }
        let Ok(blob) = base64::engine::general_purpose::STANDARD.decode(key) else {
            continue;
        };
        let name = hosts.split(',').next().unwrap_or(hosts).to_owned();
        names.entry(ssh_fingerprint(&blob)).or_insert(name);
    }
    names
}

/// A name for the host with this host key: a well-known host, or a name from the user's own
/// `known_hosts`. Never a name that the agent supplied.
fn host_name_for(fingerprint: &str, user_known_hosts: Option<&Path>) -> Option<String> {
    if let Some((_, name)) = WELL_KNOWN_HOST_KEYS
        .iter()
        .find(|(known, _)| *known == fingerprint)
    {
        return Some((*name).to_owned());
    }
    let text = std::fs::read_to_string(user_known_hosts?).ok()?;
    known_host_names(&text).remove(fingerprint)
}

/// One key of the user's own SSH agent: the public facts the user needs to link it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct UserAgentKey {
    /// Fingerprint (`SHA256:…`).
    pub fingerprint: String,
    /// Key type, for example `ssh-ed25519`.
    pub key_type: String,
    /// The key's comment.
    pub comment: String,
}

/// Parses the output of `ssh-add -L` (one public key per line).
pub fn parse_agent_keys(listing: &str) -> Vec<UserAgentKey> {
    listing
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let key_type = fields.next()?;
            let blob = base64::engine::general_purpose::STANDARD
                .decode(fields.next()?)
                .ok()?;
            Some(UserAgentKey {
                fingerprint: ssh_fingerprint(&blob),
                key_type: key_type.to_owned(),
                comment: fields.collect::<Vec<_>>().join(" "),
            })
        })
        .collect()
}

/// Lists the public keys in the user's own SSH agent, for the "link a key" setting. It reads
/// public keys only. Blocking: call it off the async runtime.
pub fn user_agent_keys() -> Result<Vec<UserAgentKey>, String> {
    if std::env::var_os("SSH_AUTH_SOCK").is_none() {
        return Err("No SSH agent is running for this user (SSH_AUTH_SOCK is not set).".to_owned());
    }
    let output = std::process::Command::new("/usr/bin/ssh-add")
        .arg("-L")
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("could not run ssh-add: {e}"))?;
    // Exit code 1 with "The agent has no identities." is an empty list, not an error.
    Ok(parse_agent_keys(&String::from_utf8_lossy(&output.stdout)))
}

struct SessionSshAuthorizer {
    db: StorageDb,
    policy_paths: SandboxPolicyPaths,
    subject: AccessSubject,
    /// Ask the user about a new host. When `false`, every host is allowed (and logged).
    ask: bool,
    user_known_hosts: Option<PathBuf>,
}

impl SessionSshAuthorizer {
    async fn audit(&self, attempt: &SshSignAttempt, host_name: Option<&str>, allowed: bool) {
        let actor = self
            .subject
            .bot_id
            .as_ref()
            .map(|bot| bot.as_str().to_owned())
            .unwrap_or_else(|| self.subject.session_id.as_str().to_owned());
        let entry = NewAuditLog {
            timestamp_ms: chrono::Utc::now().timestamp_millis(),
            actor,
            action_kind: AUDIT_SSH_KEY_USE.to_owned(),
            target: host_name
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| attempt.host_key_fingerprint.clone()),
            decision: if allowed { "allow" } else { "deny" }.to_owned(),
            details: serde_json::json!({
                "session_id": self.subject.session_id.as_str(),
                "key": attempt.key_fingerprint,
                "key_comment": attempt.key_comment,
                "user_key": attempt.user_key,
                "host_key": attempt.host_key_fingerprint,
                "host_name": host_name,
                "login": attempt.user,
            }),
        };
        if let Err(err) = self.db.audit().insert_audit_log(&entry).await {
            tracing::warn!(error = %err, "could not write the SSH audit log");
        }
    }
}

impl SshSignAuthorizer for SessionSshAuthorizer {
    fn authorize<'a>(&'a self, attempt: &'a SshSignAttempt) -> SshSignFuture<'a> {
        Box::pin(async move {
            let host_name = host_name_for(
                &attempt.host_key_fingerprint,
                self.user_known_hosts.as_deref(),
            );
            let allowed = if self.ask {
                let outcome = request_access(
                    &self.db,
                    None,
                    &self.policy_paths,
                    &self.subject,
                    AccessRequest::SshHost {
                        host_key_fingerprint: attempt.host_key_fingerprint.clone(),
                        host_name: host_name.clone(),
                    },
                    &format!(
                        "SSH login as `{}` with the key {} ({})",
                        attempt.user, attempt.key_comment, attempt.key_fingerprint
                    ),
                    SOURCE_SSH_AGENT,
                    HOST_APPROVAL_WAIT,
                )
                .await;
                matches!(outcome, AccessOutcome::Granted { .. })
            } else {
                true
            };
            self.audit(attempt, host_name.as_deref(), allowed).await;
            allowed
        })
    }
}

/// Starts the agent of one turn on `socket`. Dropping the guard stops it.
pub(crate) fn start(
    shared: &Arc<RuntimeShared>,
    runtime: &tokio::runtime::Handle,
    socket: &Path,
    keys: &[SecretRef],
    subject: &AccessSubject,
    ask_before_new_host: bool,
) -> Result<TurnGuard, String> {
    let mut private_keys = Vec::new();
    let mut linked: HashSet<String> = HashSet::new();
    for key in keys {
        if let Some(fingerprint) = key.name.strip_prefix(USER_SSH_KEY_PREFIX) {
            linked.insert(fingerprint.to_owned());
            continue;
        }
        let store = shared
            .ssh_keys
            .as_ref()
            .ok_or_else(|| "SSH keys are not available on this node".to_owned())?;
        private_keys.push(
            store
                .private_key(&key.name)
                .map_err(|e| format!("Could not read SSH key {}: {e}", key.label))?,
        );
    }
    // The private stock agent. It also checks host bindings, so it runs even without a key.
    let vault_socket = socket.with_file_name("ssh-up.sock");
    let vault_agent = SshAgentBroker::start(&vault_socket, &private_keys)
        .map_err(|e| format!("Could not start the SSH agent for this turn: {e}"))?;
    let user_agent = (!linked.is_empty())
        .then(|| std::env::var_os("SSH_AUTH_SOCK").map(PathBuf::from))
        .flatten()
        .map(|path| (path, linked));

    let authorizer = Arc::new(SessionSshAuthorizer {
        db: shared.db.clone(),
        policy_paths: SandboxPolicyPaths::from_config(&shared.config),
        subject: subject.clone(),
        ask: ask_before_new_host,
        user_known_hosts: shared
            .config
            .user_home
            .as_ref()
            .map(|home| home.join(".ssh").join("known_hosts")),
    });
    let proxy = SshAgentProxy::start(
        runtime,
        SshAgentProxyConfig {
            socket: socket.to_path_buf(),
            vault_agent: vault_socket,
            user_agent,
            authorizer,
        },
    )
    .map_err(|e| format!("Could not start the SSH agent for this turn: {e}"))?;
    // The proxy stops first, then the stock agent behind it.
    Ok(Box::new((proxy, vault_agent)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::{load_access_view, resolve_request};
    use bs_proto::{BotId, SessionId};
    use bs_security::GrantScope;

    fn authorizer(db: &StorageDb, session: &str, ask: bool) -> Arc<SessionSshAuthorizer> {
        Arc::new(SessionSshAuthorizer {
            db: db.clone(),
            policy_paths: SandboxPolicyPaths {
                user_home: None,
                bot_swarm_home: PathBuf::from("/nonexistent/.bot-swarm"),
            },
            subject: AccessSubject {
                session_id: SessionId::new(session),
                bot_id: Some(BotId::new("bot_main")),
                project_id: None,
                interactive: true,
                cancel: None,
            },
            ask,
            user_known_hosts: None,
        })
    }

    fn attempt(host_key: &str) -> SshSignAttempt {
        SshSignAttempt {
            key_fingerprint: "SHA256:key".to_owned(),
            key_comment: "bot-swarm:bot._.bot_main".to_owned(),
            host_key_fingerprint: host_key.to_owned(),
            user: "git".to_owned(),
            user_key: false,
        }
    }

    #[tokio::test]
    async fn a_new_host_waits_for_the_user_and_the_grant_holds_for_the_bot() {
        let db = StorageDb::open_in_memory().await.expect("db");
        let github = "SHA256:+DiY3wvvV6TuJJhbpZisF/zLDA0zPMSvHdkr4UvCOqU";

        let first = authorizer(&db, "sess_1", true);
        let waiting = tokio::spawn({
            let first = Arc::clone(&first);
            async move { first.authorize(&attempt(github)).await }
        });
        let pending = loop {
            let view = load_access_view(&db).await.expect("view");
            if let Some(request) = view.pending.into_iter().next() {
                break request;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert_eq!(pending.kind, "ssh_host");
        assert_eq!(pending.source, SOURCE_SSH_AGENT);
        assert!(
            pending.summary.contains("github.com"),
            "{}",
            pending.summary
        );
        assert!(
            pending.reason.contains("login as `git`"),
            "{}",
            pending.reason
        );
        resolve_request(&db, &pending.id, true, GrantScope::Bot, "user")
            .await
            .expect("resolve");
        assert!(waiting.await.expect("join"));

        // Another session of the same Bot: the host is already approved.
        assert!(
            authorizer(&db, "sess_2", true)
                .authorize(&attempt(github))
                .await
        );
        assert!(load_access_view(&db)
            .await
            .expect("view")
            .pending
            .is_empty());

        // With the question switched off, every host passes, and each use is still logged.
        assert!(
            authorizer(&db, "sess_3", false)
                .authorize(&attempt("SHA256:other"))
                .await
        );
        let uses = db
            .audit()
            .list_audit_logs(None, Some(AUDIT_SSH_KEY_USE))
            .await
            .expect("audit");
        assert_eq!(uses.len(), 3);
        assert!(uses.iter().all(|log| log.decision == "allow"));
        assert_eq!(uses[2].target, "github.com");
        assert_eq!(uses[0].target, "SHA256:other");
    }

    #[test]
    fn agent_listings_parse_to_fingerprints() {
        let keys = parse_agent_keys(
            "ssh-ed25519 AAAA work laptop\nThe agent has no identities.\nssh-rsa AAAA\n",
        );
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0].fingerprint, ssh_fingerprint(&[0, 0, 0]));
        assert_eq!(keys[0].comment, "work laptop");
        assert_eq!(keys[1].key_type, "ssh-rsa");
        assert_eq!(keys[1].comment, "");
    }

    #[test]
    fn host_names_come_from_trusted_lists_only() {
        // `AAAA` decodes to three zero bytes; the fingerprint is of that blob.
        let fingerprint = ssh_fingerprint(&[0, 0, 0]);
        let known_hosts = "# comment\n\
             |1|hashed|entry ssh-ed25519 AAAA\n\
             @cert-authority *.example.com ssh-ed25519 AAAA\n\
             build.example.com,10.0.0.5 ssh-ed25519 AAAA optional comment\n\
             other.example.com ssh-ed25519 AAAA\n\
             broken line\n";
        let names = known_host_names(known_hosts);
        assert_eq!(names.len(), 1);
        assert_eq!(
            names.get(&fingerprint).map(String::as_str),
            Some("build.example.com")
        );

        assert_eq!(
            host_name_for("SHA256:+DiY3wvvV6TuJJhbpZisF/zLDA0zPMSvHdkr4UvCOqU", None).as_deref(),
            Some("github.com")
        );
        assert_eq!(host_name_for("SHA256:unknown", None), None);
    }
}
