//! Bot secrets for one turn: the policy check, the leases, and the placeholders the agent sees.
//!
//! A Bot lists vault secrets in `allowed_secrets` (bot.toml). The user stores each one with a
//! sink policy (the hosts it may be sent to). For a CLI turn, Core mints a lease per secret and
//! gives the agent only the placeholder `{{BS_SECRET:<name>:<token>}}` in an environment
//! variable. The session gateway puts the real value in when a request goes to an allowed
//! host. Every lease of a session is revoked when its turn ends.

use std::sync::Arc;
use std::time::Duration;

use bs_mcp::McpSessionPrincipal;
use bs_proto::{PolicyAction, PolicyCheckContext, PolicyDecision, SessionId};
use bs_storage::bot_secret_vault_name;
use bs_vault::{GatewaySecretLeases, SecretLeaseManager, SecretSinkPolicy};

use crate::runtime::RuntimeShared;

/// Lifetime of a lease. Leases are revoked when the turn ends; this is only the upper bound.
pub(crate) const SECRET_LEASE_TTL: Duration = Duration::from_secs(4 * 60 * 60);
/// Environment variable with the base URL of the gateway's secret door.
pub(crate) const ENV_SECRET_GATEWAY: &str = "BS_SECRET_GATEWAY";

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
        let policy = SecretSinkPolicy {
            allowed_domains: record.allowed_domains.clone(),
            ..SecretSinkPolicy::default()
        };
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
    matches!(name, "anthropic" | "openai" | "gemini")
}

#[cfg(test)]
mod tests {
    use super::*;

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
