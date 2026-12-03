//! Session-scoped ephemeral secret lease minting, sink validation, and revocation.

use crate::store::{validate_secret_name, SecretSinkPolicy, SecretStore, SinkTarget, VaultError};
use bs_proto::{SecretLeaseId, SessionId};
use rand::rngs::OsRng;
use rand::{RngCore, TryRngCore};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

#[derive(Debug, Clone)]
struct ActiveLease {
    session_id: SessionId,
    secret_name: String,
    policy: SecretSinkPolicy,
    expires_at: Instant,
}

/// Proof that the user approved one use of a secret by one session (review-3 S-L2).
///
/// A secret whose [`SecretSinkPolicy::require_per_use_approval`] is set can be leased only
/// through [`SecretLeaseManager::mint_lease_approved`], which consumes one of these. The
/// approval is bound to the session and the secret it was given for, is not `Clone`, and is
/// spent by the lease it mints, so one approval yields one lease.
#[derive(Debug)]
pub struct PerUseApproval {
    session_id: SessionId,
    secret_name: String,
    approved_by: String,
}

impl PerUseApproval {
    /// Records that `approved_by` (the user, or the trusted Core UI that asked them) approved
    /// one use of `secret_name` by `session_id`. Call this only from the code that received
    /// the user's decision.
    pub fn granted(
        session_id: &SessionId,
        secret_name: &str,
        approved_by: impl Into<String>,
    ) -> Self {
        Self {
            session_id: session_id.clone(),
            secret_name: secret_name.to_owned(),
            approved_by: approved_by.into(),
        }
    }
}

/// Manages short-lived session-bound secret placeholders (`{{BS_SECRET:<name>:<token>}}`).
pub struct SecretLeaseManager {
    store: Arc<dyn SecretStore>,
    leases: RwLock<HashMap<String, ActiveLease>>,
}

impl SecretLeaseManager {
    /// Creates a new lease manager backed by the given [`SecretStore`].
    pub fn new(store: Arc<dyn SecretStore>) -> Self {
        Self {
            store,
            leases: RwLock::new(HashMap::new()),
        }
    }

    /// Mints a short-lived placeholder lease bound to `session_id` and `policy`.
    ///
    /// Refuses a secret whose policy requires per-use approval: use
    /// [`Self::mint_lease_approved`] with the user's [`PerUseApproval`] instead.
    pub fn mint_lease(
        &self,
        session_id: &SessionId,
        secret_name: &str,
        policy: SecretSinkPolicy,
        ttl: Duration,
    ) -> Result<SecretLeaseId, VaultError> {
        if policy.require_per_use_approval {
            return Err(VaultError::PerUseApprovalRequired(secret_name.to_owned()));
        }
        self.mint(session_id, secret_name, policy, ttl)
    }

    /// Mints a lease for one approved use. `approval` must be for this session and secret.
    pub fn mint_lease_approved(
        &self,
        session_id: &SessionId,
        secret_name: &str,
        policy: SecretSinkPolicy,
        ttl: Duration,
        approval: PerUseApproval,
    ) -> Result<SecretLeaseId, VaultError> {
        if approval.session_id != *session_id {
            return Err(VaultError::SessionMismatch(session_id.clone()));
        }
        if approval.secret_name != secret_name {
            return Err(VaultError::PerUseApprovalRequired(secret_name.to_owned()));
        }
        tracing::info!(
            session_id = %session_id,
            secret_name = %secret_name,
            approved_by = %approval.approved_by,
            "minting a secret lease for one approved use"
        );
        self.mint(session_id, secret_name, policy, ttl)
    }

    fn mint(
        &self,
        session_id: &SessionId,
        secret_name: &str,
        policy: SecretSinkPolicy,
        ttl: Duration,
    ) -> Result<SecretLeaseId, VaultError> {
        validate_secret_name(secret_name)?;
        // Verify the store is unlocked and the secret exists without retaining raw bytes.
        let _secret_probe = self.store.get_secret(secret_name)?;

        let expires_at = Instant::now()
            .checked_add(ttl)
            .ok_or_else(|| VaultError::Backend("lease TTL duration overflow".to_owned()))?;

        let mut token_bytes = [0u8; 6];
        OsRng.unwrap_err().fill_bytes(&mut token_bytes);
        let token = hex::encode(token_bytes);
        let lease_id = SecretLeaseId::format_placeholder(secret_name, &token);

        let entry = ActiveLease {
            session_id: session_id.clone(),
            secret_name: secret_name.to_owned(),
            policy,
            expires_at,
        };

        let mut guard = self.leases.write().map_err(|_| VaultError::LockPoisoned)?;
        guard.insert(lease_id.as_str().to_owned(), entry);
        tracing::debug!(
            session_id = %session_id,
            secret_name = %secret_name,
            "minted ephemeral secret lease"
        );
        Ok(lease_id)
    }

    /// Resolves `placeholder` for `session_id` after verifying expiry and sink policy.
    pub fn resolve_for_sink(
        &self,
        placeholder: &str,
        session_id: &SessionId,
        sink: &SinkTarget,
    ) -> Result<Zeroizing<String>, VaultError> {
        let lease = {
            let guard = self.leases.read().map_err(|_| VaultError::LockPoisoned)?;
            guard.get(placeholder).cloned()
        }
        .ok_or(VaultError::LeaseNotFound)?;

        if lease.session_id != *session_id {
            return Err(VaultError::SessionMismatch(session_id.clone()));
        }

        if Instant::now() >= lease.expires_at {
            if let Ok(mut guard) = self.leases.write() {
                guard.remove(placeholder);
            }
            return Err(VaultError::LeaseExpired);
        }

        validate_sink_policy(&lease.secret_name, &lease.policy, sink)?;
        self.store.get_secret(&lease.secret_name)
    }

    /// Revokes all active leases bound to `session_id`.
    pub fn revoke_session_leases(&self, session_id: &SessionId) {
        if let Ok(mut guard) = self.leases.write() {
            let before = guard.len();
            guard.retain(|_, lease| &lease.session_id != session_id);
            let revoked = before.saturating_sub(guard.len());
            if revoked > 0 {
                tracing::debug!(session_id = %session_id, revoked, "revoked session secret leases");
            }
        }
    }

    /// Revokes the one lease `placeholder` (`{{BS_SECRET:<name>:<token>}}`). Returns `true` if it
    /// was active. Other leases of its session stay.
    pub fn revoke_lease(&self, placeholder: &str) -> bool {
        self.leases
            .write()
            .map(|mut guard| guard.remove(placeholder).is_some())
            .unwrap_or(false)
    }

    /// Returns the number of currently tracked leases (including not-yet-purged expired ones).
    pub fn active_lease_count(&self) -> Result<usize, VaultError> {
        let guard = self.leases.read().map_err(|_| VaultError::LockPoisoned)?;
        Ok(guard.len())
    }
}

fn normalize_hostname(host: &str) -> &str {
    host.trim().trim_end_matches('.')
}

fn validate_sink_policy(
    secret_name: &str,
    policy: &SecretSinkPolicy,
    sink: &SinkTarget,
) -> Result<(), VaultError> {
    match sink {
        SinkTarget::HttpsDomain(domain) => {
            let target = normalize_hostname(domain);
            let allowed = !target.is_empty()
                && policy.allowed_domains.iter().any(|allowed_domain| {
                    let candidate = normalize_hostname(allowed_domain);
                    !candidate.is_empty() && candidate.eq_ignore_ascii_case(target)
                });
            if !allowed {
                return Err(VaultError::DomainNotAllowed {
                    secret_name: secret_name.to_owned(),
                    domain: domain.clone(),
                });
            }
            Ok(())
        }
        SinkTarget::SudoAskpass => {
            if !policy.allow_sudo_askpass {
                return Err(VaultError::SinkNotAllowed {
                    secret_name: secret_name.to_owned(),
                    sink: "sudo_askpass".to_owned(),
                });
            }
            Ok(())
        }
        SinkTarget::SshKey => {
            if !policy.allow_ssh_key {
                return Err(VaultError::SinkNotAllowed {
                    secret_name: secret_name.to_owned(),
                    sink: "ssh_key".to_owned(),
                });
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::InMemorySecretStore;
    use anyhow::Result;

    fn stripe_policy() -> SecretSinkPolicy {
        SecretSinkPolicy {
            allowed_domains: vec!["api.stripe.com".to_owned()],
            allow_sudo_askpass: false,
            allow_ssh_key: false,
            require_per_use_approval: false,
        }
    }

    #[test]
    fn per_use_secret_needs_a_matching_approval_to_mint() -> Result<()> {
        let store = Arc::new(InMemorySecretStore::new());
        store.put_secret("stripe_prod", Zeroizing::new("sk_live_test_999".to_owned()))?;
        let mgr = SecretLeaseManager::new(store);
        let sess = SessionId::new_ulid();
        let other = SessionId::new_ulid();
        let policy = SecretSinkPolicy {
            require_per_use_approval: true,
            ..stripe_policy()
        };
        let ttl = Duration::from_secs(60);

        assert!(matches!(
            mgr.mint_lease(&sess, "stripe_prod", policy.clone(), ttl),
            Err(VaultError::PerUseApprovalRequired(_))
        ));
        assert!(mgr
            .mint_lease_approved(
                &sess,
                "stripe_prod",
                policy.clone(),
                ttl,
                PerUseApproval::granted(&other, "stripe_prod", "user"),
            )
            .is_err());
        assert!(mgr
            .mint_lease_approved(
                &sess,
                "stripe_prod",
                policy.clone(),
                ttl,
                PerUseApproval::granted(&sess, "other_secret", "user"),
            )
            .is_err());
        assert_eq!(mgr.active_lease_count()?, 0);
        mgr.mint_lease_approved(
            &sess,
            "stripe_prod",
            policy,
            ttl,
            PerUseApproval::granted(&sess, "stripe_prod", "user"),
        )?;
        assert_eq!(mgr.active_lease_count()?, 1);
        Ok(())
    }

    #[test]
    fn mint_and_resolve_allowed_domain_case_insensitive() -> Result<()> {
        let store = Arc::new(InMemorySecretStore::new());
        store.put_secret("stripe_prod", Zeroizing::new("sk_live_test_999".to_owned()))?;
        let mgr = SecretLeaseManager::new(store);
        let sess = SessionId::new_ulid();

        let lease = mgr.mint_lease(
            &sess,
            "stripe_prod",
            stripe_policy(),
            Duration::from_secs(60),
        )?;

        let s = lease.as_str();
        assert!(s.starts_with("{{BS_SECRET:stripe_prod:"));
        assert!(s.ends_with("}}"));
        let token_part = &s["{{BS_SECRET:stripe_prod:".len()..s.len() - 2];
        assert_eq!(token_part.len(), 12);
        assert!(token_part.chars().all(|c| c.is_ascii_hexdigit()));

        let resolved = mgr.resolve_for_sink(
            lease.as_str(),
            &sess,
            &SinkTarget::HttpsDomain("API.STRIPE.COM".to_owned()),
        )?;
        assert_eq!(resolved.as_str(), "sk_live_test_999");
        Ok(())
    }

    #[test]
    fn revoke_lease_ends_one_lease_only() -> Result<()> {
        let store = Arc::new(InMemorySecretStore::new());
        store.put_secret("stripe_prod", Zeroizing::new("sk_live_test_999".to_owned()))?;
        let mgr = SecretLeaseManager::new(store);
        let sess = SessionId::new_ulid();
        let sink = SinkTarget::HttpsDomain("api.stripe.com".to_owned());
        let first = mgr.mint_lease(
            &sess,
            "stripe_prod",
            stripe_policy(),
            Duration::from_secs(60),
        )?;
        let second = mgr.mint_lease(
            &sess,
            "stripe_prod",
            stripe_policy(),
            Duration::from_secs(60),
        )?;

        assert!(mgr.revoke_lease(first.as_str()));
        assert!(!mgr.revoke_lease(first.as_str()));
        assert!(matches!(
            mgr.resolve_for_sink(first.as_str(), &sess, &sink),
            Err(VaultError::LeaseNotFound)
        ));
        assert_eq!(
            mgr.resolve_for_sink(second.as_str(), &sess, &sink)?
                .as_str(),
            "sk_live_test_999"
        );
        Ok(())
    }

    #[test]
    fn rejects_disallowed_domain_and_sinks() -> Result<()> {
        let store = Arc::new(InMemorySecretStore::new());
        store.put_secret("stripe_prod", Zeroizing::new("sk_live_test_999".to_owned()))?;
        let mgr = SecretLeaseManager::new(store);
        let sess = SessionId::new_ulid();

        let lease = mgr.mint_lease(
            &sess,
            "stripe_prod",
            stripe_policy(),
            Duration::from_secs(60),
        )?;

        for bad_domain in [
            "evil.com",
            "api.stripe.com.evil.com",
            "notapi.stripe.com",
            "",
        ] {
            let err = mgr.resolve_for_sink(
                lease.as_str(),
                &sess,
                &SinkTarget::HttpsDomain(bad_domain.to_owned()),
            );
            assert!(
                matches!(err, Err(VaultError::DomainNotAllowed { .. })),
                "expected DomainNotAllowed for {bad_domain:?}, got {err:?}"
            );
        }

        assert!(matches!(
            mgr.resolve_for_sink(lease.as_str(), &sess, &SinkTarget::SudoAskpass),
            Err(VaultError::SinkNotAllowed { .. })
        ));
        assert!(matches!(
            mgr.resolve_for_sink(lease.as_str(), &sess, &SinkTarget::SshKey),
            Err(VaultError::SinkNotAllowed { .. })
        ));
        Ok(())
    }

    #[test]
    fn rejects_wrong_session_id() -> Result<()> {
        let store = Arc::new(InMemorySecretStore::new());
        store.put_secret("stripe_prod", Zeroizing::new("sk_live_test_999".to_owned()))?;
        let mgr = SecretLeaseManager::new(store);
        let sess_owner = SessionId::new_ulid();
        let sess_other = SessionId::new_ulid();

        let lease = mgr.mint_lease(
            &sess_owner,
            "stripe_prod",
            stripe_policy(),
            Duration::from_secs(60),
        )?;

        let err = mgr.resolve_for_sink(
            lease.as_str(),
            &sess_other,
            &SinkTarget::HttpsDomain("api.stripe.com".to_owned()),
        );
        assert!(matches!(err, Err(VaultError::SessionMismatch(id)) if id == sess_other));
        Ok(())
    }

    #[test]
    fn rejects_expired_lease() -> Result<()> {
        let store = Arc::new(InMemorySecretStore::new());
        store.put_secret("stripe_prod", Zeroizing::new("sk_live_test_999".to_owned()))?;
        let mgr = SecretLeaseManager::new(store);
        let sess = SessionId::new_ulid();

        let lease = mgr.mint_lease(&sess, "stripe_prod", stripe_policy(), Duration::ZERO)?;

        let err = mgr.resolve_for_sink(
            lease.as_str(),
            &sess,
            &SinkTarget::HttpsDomain("api.stripe.com".to_owned()),
        );
        assert!(matches!(err, Err(VaultError::LeaseExpired)));
        assert_eq!(mgr.active_lease_count()?, 0);
        Ok(())
    }

    #[test]
    fn revoke_session_leases_removes_only_target_session() -> Result<()> {
        let store = Arc::new(InMemorySecretStore::new());
        store.put_secret("stripe_prod", Zeroizing::new("sk_live_test_999".to_owned()))?;
        let mgr = SecretLeaseManager::new(store);
        let sess_a = SessionId::new_ulid();
        let sess_b = SessionId::new_ulid();

        let lease_a = mgr.mint_lease(
            &sess_a,
            "stripe_prod",
            stripe_policy(),
            Duration::from_secs(60),
        )?;
        let lease_b = mgr.mint_lease(
            &sess_b,
            "stripe_prod",
            stripe_policy(),
            Duration::from_secs(60),
        )?;

        mgr.revoke_session_leases(&sess_a);

        let err_a = mgr.resolve_for_sink(
            lease_a.as_str(),
            &sess_a,
            &SinkTarget::HttpsDomain("api.stripe.com".to_owned()),
        );
        assert!(matches!(err_a, Err(VaultError::LeaseNotFound)));

        let ok_b = mgr.resolve_for_sink(
            lease_b.as_str(),
            &sess_b,
            &SinkTarget::HttpsDomain("api.stripe.com".to_owned()),
        )?;
        assert_eq!(ok_b.as_str(), "sk_live_test_999");
        Ok(())
    }

    #[test]
    fn mint_missing_secret_fails_and_sudo_ssh_allowed_when_enabled() -> Result<()> {
        let store = Arc::new(InMemorySecretStore::new());
        let mgr = SecretLeaseManager::new(store.clone());
        let sess = SessionId::new_ulid();

        assert!(matches!(
            mgr.mint_lease(&sess, "missing", stripe_policy(), Duration::from_secs(10)),
            Err(VaultError::SecretNotFound(_))
        ));

        store.put_secret("sudo_pass", Zeroizing::new("hunter2_pw".to_owned()))?;
        let policy = SecretSinkPolicy {
            allowed_domains: vec![],
            allow_sudo_askpass: true,
            allow_ssh_key: true,
            require_per_use_approval: true,
        };
        let lease = mgr.mint_lease_approved(
            &sess,
            "sudo_pass",
            policy,
            Duration::from_secs(30),
            PerUseApproval::granted(&sess, "sudo_pass", "user"),
        )?;
        assert_eq!(
            mgr.resolve_for_sink(lease.as_str(), &sess, &SinkTarget::SudoAskpass)?
                .as_str(),
            "hunter2_pw"
        );
        assert_eq!(
            mgr.resolve_for_sink(lease.as_str(), &sess, &SinkTarget::SshKey)?
                .as_str(),
            "hunter2_pw"
        );
        Ok(())
    }
}
