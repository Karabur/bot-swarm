//! Bot secrets for one turn: the policy check, the leases, and the placeholders the agent sees.
//!
//! A Bot lists vault secrets in `allowed_secrets` (bot.toml). The user stores each one with a
//! sink policy (the hosts it may be sent to). For a CLI turn, Core mints a lease per secret and
//! gives the agent only the placeholder `{{BS_SECRET:<name>:<token>}}` in an environment
//! variable. The session gateway puts the real value in when a request goes to an allowed
//! host. Every lease of a session is revoked when its turn ends.
//!
//! A logic plugin leases the Bot secrets of its `permissions.secrets` itself, during a tool
//! call ([`PluginSecretBroker`]): same records, same sink policy, same policy check. Its lease
//! is bound to the calling session and revoked when the call ends.

use std::sync::{Arc, Weak};
use std::time::Duration;

use bs_mcp::McpSessionPrincipal;
use bs_plugins::{PluginSecretLeaser, SecretLeaseFuture};
use bs_proto::{PolicyAction, PolicyCheckContext, PolicyDecision, SessionId};
use bs_storage::{bot_secret_vault_name, VaultSecretRecord};
use bs_vault::{GatewaySecretLeases, SecretLeaseManager, SecretSinkPolicy};

use crate::runtime::RuntimeShared;

/// Lifetime of a lease. Leases are revoked when the turn ends; this is only the upper bound.
pub(crate) const SECRET_LEASE_TTL: Duration = Duration::from_secs(4 * 60 * 60);
/// Environment variable with the base URL of the gateway's secret door.
pub(crate) const ENV_SECRET_GATEWAY: &str = "BS_SECRET_GATEWAY";

/// The HTTPS sink policy for a stored Bot secret, sent only to `allowed_domains`. It carries
/// the record's per-use approval setting, so the lease manager refuses to mint a lease for
/// such a secret without the user's approval even if a caller forgets to check
/// (review-3 S-L2).
pub(crate) fn https_sink_policy(
    record: &VaultSecretRecord,
    allowed_domains: Vec<String>,
) -> SecretSinkPolicy {
    SecretSinkPolicy {
        allowed_domains,
        require_per_use_approval: record.require_per_use_approval,
        ..SecretSinkPolicy::default()
    }
}

/// Asks the policy gate whether the session may lease `secret_name` for `sink_kind`.
///
/// Returns the user-facing reason when the answer is not `Allow`. A gate that wants the user's
/// approval refuses for now: secret leases have no approval prompt yet.
pub(crate) fn check_secret_lease(
    shared: &RuntimeShared,
    principal: &McpSessionPrincipal,
    secret_name: &str,
    sink_kind: &str,
) -> Result<(), String> {
    check_secret_lease_for(
        shared,
        &principal.to_policy_context(),
        secret_name,
        sink_kind,
    )
}

/// [`check_secret_lease`] for a caller given as a policy context (a context mount used for
/// an MCP session or a paired device).
pub(crate) fn check_secret_lease_for(
    shared: &RuntimeShared,
    ctx: &PolicyCheckContext,
    secret_name: &str,
    sink_kind: &str,
) -> Result<(), String> {
    let decision = shared.policy_gate.check(
        ctx,
        &PolicyAction::SecretLeaseRequest {
            secret_name: secret_name.to_owned(),
            sink_kind: sink_kind.to_owned(),
        },
    );
    match decision {
        PolicyDecision::Allow => Ok(()),
        PolicyDecision::Deny { reason } => Err(format!(
            "the policy refused the secret `{secret_name}`: {reason}"
        )),
        PolicyDecision::RequireUserApproval { prompt } => Err(format!(
            "the secret `{secret_name}` needs your approval ({prompt}), and secret leases cannot \
             ask for it yet"
        )),
    }
}

/// Lifetime of a lease of a logic plugin. A call ends within its time budget (5 s) and the
/// lease is revoked then; this is only the upper bound.
pub(crate) const PLUGIN_SECRET_LEASE_TTL: Duration = Duration::from_secs(60);

/// Mints Bot secret leases for logic plugins (`bs.secrets.lease`).
///
/// The QuickJS runtime asks only during a tool call and only for a secret in the plugin's
/// `permissions.secrets` (which the user approved). The lease uses the secret's stored sink
/// policy and is bound to the calling agent session.
pub(crate) struct PluginSecretBroker {
    shared: Weak<RuntimeShared>,
}

impl PluginSecretBroker {
    pub(crate) fn new(shared: Weak<RuntimeShared>) -> Self {
        Self { shared }
    }
}

impl PluginSecretLeaser for PluginSecretBroker {
    fn lease<'a>(
        &'a self,
        plugin_id: &'a str,
        caller: &'a McpSessionPrincipal,
        secret_name: &'a str,
    ) -> SecretLeaseFuture<'a> {
        Box::pin(async move {
            let shared = self
                .shared
                .upgrade()
                .ok_or_else(|| "the runtime is stopping".to_owned())?;
            let leases = shared
                .leases
                .clone()
                .ok_or_else(|| "this node has no secret store".to_owned())?;
            let record = match shared.db.vault_secrets().get(secret_name).await {
                Ok(Some(record)) => record,
                Ok(None) => {
                    return Err(format!(
                        "the secret `{secret_name}` is not stored (add it under Bot secrets in \
                         Access & Security)"
                    ))
                }
                Err(err) => {
                    return Err(format!("could not read the secret `{secret_name}`: {err}"))
                }
            };
            if record.allowed_domains.is_empty() {
                return Err(format!(
                    "the secret `{secret_name}` has no allowed host, so it cannot be sent anywhere"
                ));
            }
            if record.require_per_use_approval {
                return Err(format!(
                    "the secret `{secret_name}` needs your approval for each use, and plugins \
                     cannot ask for it yet"
                ));
            }
            check_secret_lease(&shared, caller, secret_name, &format!("plugin:{plugin_id}"))?;
            let policy = https_sink_policy(&record, record.allowed_domains.clone());
            let vault_name = bot_secret_vault_name(secret_name);
            let session_id = caller.session_id.clone();
            // Minting reads the store (the Keychain may block): keep it off the async workers.
            let minted = tokio::task::spawn_blocking(move || {
                leases.mint_lease(&session_id, &vault_name, policy, PLUGIN_SECRET_LEASE_TTL)
            })
            .await
            .map_err(|err| format!("the secret `{secret_name}` is not available: {err}"))?
            .map_err(|err| format!("the secret `{secret_name}` is not available: {err}"))?;
            tracing::info!(
                plugin = %plugin_id,
                secret = %secret_name,
                session_id = %caller.session_id,
                "logic plugin leased a Bot secret for a tool call"
            );
            Ok(minted.as_str().to_owned())
        })
    }

    fn revoke(&self, placeholder: &str) {
        if let Some(leases) = self.shared.upgrade().and_then(|s| s.leases.clone()) {
            leases.revoke_lease(placeholder);
        }
    }
}

/// Revokes every lease of a session when the turn ends.
pub(crate) struct LeaseRevoker {
    leases: Arc<SecretLeaseManager>,
    session_id: SessionId,
}

impl LeaseRevoker {
    pub(crate) fn new(leases: Arc<SecretLeaseManager>, session_id: SessionId) -> Self {
        Self { leases, session_id }
    }
}

impl Drop for LeaseRevoker {
    fn drop(&mut self) {
        self.leases.revoke_session_leases(&self.session_id);
    }
}

/// The Bot secrets prepared for one CLI turn.
#[derive(Default)]
pub(crate) struct TurnSecrets {
    /// Hosts the gateway must serve.
    pub hosts: Vec<String>,
    /// `(variable, placeholder)` for the agent's environment.
    pub env: Vec<(String, String)>,
    /// `(name, hosts)` of each usable secret, for the preamble.
    pub usable: Vec<(String, Vec<String>)>,
    /// Why a listed secret is not usable, for the user.
    pub notices: Vec<String>,
    /// The leases, for the gateway. `None` when no secret is usable.
    pub gateway_leases: Option<GatewaySecretLeases>,
}

/// The environment variable that holds the placeholder of secret `name`.
pub(crate) fn placeholder_env_name(name: &str) -> String {
    let tail: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    format!("BS_SECRET_{tail}")
}

/// Prepares the secrets in `allowed` for a CLI turn of `principal`.
///
/// A secret is left out, with a notice, when it is not stored, has no allowed host, needs a
/// per-use approval, or the policy refuses it. Nothing here fails the turn.
pub(crate) async fn prepare_turn_secrets(
    shared: &Arc<RuntimeShared>,
    principal: &McpSessionPrincipal,
    allowed: &[String],
) -> TurnSecrets {
    let mut out = TurnSecrets::default();
    if allowed.is_empty() {
        return out;
    }
    let Some(leases) = shared.leases.clone() else {
        out.notices.push(
            "This Bot lists secrets in `allowed_secrets`, but this node has no secret store, so \
             they are not available."
                .to_owned(),
        );
        return out;
    };
    let repo = shared.db.vault_secrets();
    for name in allowed {
        let record = match repo.get(name).await {
            Ok(Some(record)) => record,
            Ok(None) => {
                // Provider API keys (`anthropic`, …) are used by `api:` harnesses only.
                if !is_provider_key(name) {
                    out.notices.push(format!(
                        "The secret `{name}` in `allowed_secrets` is not stored. Add it under \
                         Bot secrets in Access & Security."
                    ));
                }
                continue;
            }
            Err(err) => {
                out.notices
                    .push(format!("Could not read the secret `{name}`: {err}"));
                continue;
            }
        };
        if record.allowed_domains.is_empty() {
            out.notices.push(format!(
                "The secret `{name}` has no allowed host, so the Bot cannot send it anywhere."
            ));
            continue;
        }
        if record.require_per_use_approval {
            out.notices.push(format!(
                "The secret `{name}` needs your approval for each use. CLI sessions cannot ask \
                 for that yet, so it is not available to them."
            ));
            continue;
        }
        if let Err(reason) = check_secret_lease(shared, principal, name, "https") {
            out.notices.push(format!("Not available: {reason}."));
            continue;
        }
        let policy = https_sink_policy(&record, record.allowed_domains.clone());
        let vault_name = bot_secret_vault_name(name);
        let minting = Arc::clone(&leases);
        let session_id = principal.session_id.clone();
        // Minting reads the store (the Keychain may block): keep it off the async workers.
        let minted = tokio::task::spawn_blocking(move || {
            minting.mint_lease(&session_id, &vault_name, policy, SECRET_LEASE_TTL)
        })
        .await;
        let placeholder = match minted {
            Ok(Ok(lease)) => lease.as_str().to_owned(),
            Ok(Err(err)) => {
                out.notices
                    .push(format!("The secret `{name}` is not available: {err}."));
                continue;
            }
            Err(err) => {
                out.notices
                    .push(format!("The secret `{name}` is not available: {err}."));
                continue;
            }
        };
        out.env.push((placeholder_env_name(name), placeholder));
        out.hosts.extend(record.allowed_domains.iter().cloned());
        out.usable
            .push((name.clone(), record.allowed_domains.clone()));
    }
    out.hosts.sort();
    out.hosts.dedup();
    if !out.usable.is_empty() {
        out.gateway_leases = Some(GatewaySecretLeases {
            leases,
            session_id: principal.session_id.clone(),
        });
    }
    out
}

/// Text for the agent's system preamble about its secrets.
pub(crate) fn preamble(secrets: &TurnSecrets) -> Option<String> {
    let (first_name, first_hosts) = secrets.usable.first()?;
    let list = secrets
        .usable
        .iter()
        .map(|(name, hosts)| {
            format!(
                "- `${}`: secret `{name}`, for {}",
                placeholder_env_name(name),
                hosts.join(", ")
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let host = first_hosts.first().map(String::as_str).unwrap_or("HOST");
    Some(format!(
        "Secrets: these environment variables hold placeholders, not the real values:\n{list}\n\
         Send a request through `${ENV_SECRET_GATEWAY}` with the placeholder in a header or the \
         query string, for example: `curl -H \"Authorization: Bearer ${}\" \
         \"${ENV_SECRET_GATEWAY}/{host}/<path>\"`. Bot Swarm puts in the real value only for the \
         hosts listed. You never see the value, and answers that repeat it are redacted.",
        placeholder_env_name(first_name)
    ))
}

/// Whether `name` is the vault name of an `api:` provider key.
pub(crate) fn is_provider_key(name: &str) -> bool {
    matches!(name, "anthropic" | "openai" | "gemini" | "xai")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sink policy built from a stored record keeps its per-use approval setting, so the
    /// lease manager refuses to mint without an approval (review-3 S-L2).
    #[test]
    fn per_use_secret_cannot_be_leased_without_approval() -> anyhow::Result<()> {
        let record = VaultSecretRecord {
            name: "stripe".to_owned(),
            allowed_domains: vec!["api.stripe.com".to_owned()],
            allow_sudo_askpass: false,
            allow_ssh_key: false,
            require_per_use_approval: true,
            note: String::new(),
            created_at_ms: 1,
            updated_at_ms: 1,
        };
        let store = Arc::new(bs_vault::InMemorySecretStore::new());
        bs_vault::SecretStore::put_secret(
            store.as_ref(),
            &record.vault_name(),
            zeroize::Zeroizing::new("sk_test".to_owned()),
        )?;
        let leases = SecretLeaseManager::new(store);
        let policy = https_sink_policy(&record, record.allowed_domains.clone());
        let session = SessionId::new_ulid();
        assert!(matches!(
            leases.mint_lease(&session, &record.vault_name(), policy, SECRET_LEASE_TTL),
            Err(bs_vault::VaultError::PerUseApprovalRequired(_))
        ));
        Ok(())
    }

    #[test]
    fn placeholder_variable_names_are_shell_safe() {
        assert_eq!(placeholder_env_name("stripe_prod"), "BS_SECRET_STRIPE_PROD");
        assert_eq!(
            placeholder_env_name("linear-api.v2"),
            "BS_SECRET_LINEAR_API_V2"
        );
    }

    #[test]
    fn preamble_lists_each_usable_secret() {
        let secrets = TurnSecrets {
            usable: vec![("stripe".to_owned(), vec!["api.stripe.com".to_owned()])],
            ..TurnSecrets::default()
        };
        let text = preamble(&secrets).unwrap_or_default();
        assert!(text.contains("$BS_SECRET_STRIPE"), "{text}");
        assert!(
            text.contains("$BS_SECRET_GATEWAY/api.stripe.com/"),
            "{text}"
        );
        assert!(preamble(&TurnSecrets::default()).is_none());
    }
}
