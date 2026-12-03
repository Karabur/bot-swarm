//! Leases, scrubbers and the tracked store through the public API (review-3 OPS-TESTS-B).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use base64::Engine as _;
use bs_proto::SessionId;
use bs_vault::{
    ChunkScrubber, InMemorySecretStore, PerUseApproval, ScrubberSource, ScrubbingReader,
    SecretLeaseManager, SecretScrubber, SecretSinkPolicy, SecretStore, SinkTarget,
    TrackedSecretStore, VaultError, MIN_SCRUB_SECRET_LEN,
};
use tokio::io::AsyncReadExt;
use zeroize::Zeroizing;

fn secret(value: &str) -> Zeroizing<String> {
    Zeroizing::new(value.to_owned())
}

fn https(domain: &str) -> SinkTarget {
    SinkTarget::HttpsDomain(domain.to_owned())
}

fn domain_policy(domain: &str) -> SecretSinkPolicy {
    SecretSinkPolicy {
        allowed_domains: vec![domain.to_owned()],
        ..SecretSinkPolicy::default()
    }
}

fn store_with(entries: &[(&str, &str)]) -> Result<Arc<InMemorySecretStore>> {
    let store = Arc::new(InMemorySecretStore::new());
    for (name, value) in entries {
        store.put_secret(name, secret(value))?;
    }
    Ok(store)
}

/// A lease resolves only for its session, its sinks and while the vault is open.
#[test]
fn leases_resolve_for_their_session_and_sink_and_fail_closed() -> Result<()> {
    let store = store_with(&[
        ("stripe", "sk_live_lease_value"),
        ("sudo_pw", "sudo_lease_value"),
        ("deploy", "ssh_lease_value"),
    ])?;
    let leases = SecretLeaseManager::new(Arc::clone(&store) as Arc<dyn SecretStore>);
    let session = SessionId::new("sess_lease_a");
    let other = SessionId::new("sess_lease_b");
    let ttl = Duration::from_secs(60);

    // Domain lease: exact host, any case, a trailing dot; never a sub-domain or a parent.
    let stripe = leases.mint_lease(&session, "stripe", domain_policy("api.stripe.com"), ttl)?;
    for good in ["api.stripe.com", "API.Stripe.com", "api.stripe.com."] {
        assert_eq!(
            leases
                .resolve_for_sink(stripe.as_str(), &session, &https(good))?
                .as_str(),
            "sk_live_lease_value",
            "{good}"
        );
    }
    for bad in ["stripe.com", "x.api.stripe.com", "api.stripe.com.evil.io"] {
        assert!(
            matches!(
                leases.resolve_for_sink(stripe.as_str(), &session, &https(bad)),
                Err(VaultError::DomainNotAllowed { .. })
            ),
            "{bad}"
        );
    }
    assert!(matches!(
        leases.resolve_for_sink(stripe.as_str(), &other, &https("api.stripe.com")),
        Err(VaultError::SessionMismatch(_))
    ));
    for sink in [SinkTarget::SudoAskpass, SinkTarget::SshKey] {
        assert!(matches!(
            leases.resolve_for_sink(stripe.as_str(), &session, &sink),
            Err(VaultError::SinkNotAllowed { .. })
        ));
    }

    // Sudo and SSH leases reach only their own sink.
    let sudo = leases.mint_lease(
        &session,
        "sudo_pw",
        SecretSinkPolicy {
            allow_sudo_askpass: true,
            ..SecretSinkPolicy::default()
        },
        ttl,
    )?;
    let ssh = leases.mint_lease(
        &session,
        "deploy",
        SecretSinkPolicy {
            allow_ssh_key: true,
            ..SecretSinkPolicy::default()
        },
        ttl,
    )?;
    assert_eq!(
        leases
            .resolve_for_sink(sudo.as_str(), &session, &SinkTarget::SudoAskpass)?
            .as_str(),
        "sudo_lease_value"
    );
    assert!(leases
        .resolve_for_sink(sudo.as_str(), &session, &SinkTarget::SshKey)
        .is_err());
    assert_eq!(
        leases
            .resolve_for_sink(ssh.as_str(), &session, &SinkTarget::SshKey)?
            .as_str(),
        "ssh_lease_value"
    );
    assert!(leases
        .resolve_for_sink(ssh.as_str(), &session, &https("api.stripe.com"))
        .is_err());

    // A sealed vault resolves nothing and mints nothing.
    store.set_locked(true);
    assert!(matches!(
        leases.resolve_for_sink(stripe.as_str(), &session, &https("api.stripe.com")),
        Err(VaultError::VaultLocked)
    ));
    assert!(matches!(
        leases.mint_lease(&session, "stripe", domain_policy("api.stripe.com"), ttl),
        Err(VaultError::VaultLocked)
    ));
    store.set_locked(false);

    // A deleted secret: the lease stays, but resolves nothing.
    store.delete_secret("deploy")?;
    assert!(matches!(
        leases.resolve_for_sink(ssh.as_str(), &session, &SinkTarget::SshKey),
        Err(VaultError::SecretNotFound(_))
    ));

    // A forged placeholder for a real secret name is not a lease.
    let forged = format!(
        "{{{{BS_SECRET:stripe:{}}}}}",
        "0".repeat(stripe.as_str().len() - "{{BS_SECRET:stripe:}}".len())
    );
    assert!(matches!(
        leases.resolve_for_sink(&forged, &session, &https("api.stripe.com")),
        Err(VaultError::LeaseNotFound)
    ));

    // The end of a session ends its leases.
    let count = leases.active_lease_count()?;
    leases.revoke_session_leases(&session);
    assert_eq!(leases.active_lease_count()?, count - 3);
    assert!(matches!(
        leases.resolve_for_sink(stripe.as_str(), &session, &https("api.stripe.com")),
        Err(VaultError::LeaseNotFound)
    ));
    Ok(())
}

/// A secret that needs the user's approval for each use is leased only with an approval for
/// that session and that secret, and invalid names never mint.
#[test]
fn per_use_secrets_need_a_matching_approval() -> Result<()> {
    let store = store_with(&[("prod_db", "per_use_db_password")])?;
    let leases = SecretLeaseManager::new(store as Arc<dyn SecretStore>);
    let session = SessionId::new("sess_per_use");
    let policy = SecretSinkPolicy {
        allow_sudo_askpass: true,
        require_per_use_approval: true,
        ..SecretSinkPolicy::default()
    };
    let ttl = Duration::from_secs(30);

    assert!(matches!(
        leases.mint_lease(&session, "prod_db", policy.clone(), ttl),
        Err(VaultError::PerUseApprovalRequired(_))
    ));
    let approved = leases.mint_lease_approved(
        &session,
        "prod_db",
        policy.clone(),
        ttl,
        PerUseApproval::granted(&session, "prod_db", "approval window"),
    )?;
    assert_eq!(
        leases
            .resolve_for_sink(approved.as_str(), &session, &SinkTarget::SudoAskpass)?
            .as_str(),
        "per_use_db_password"
    );
    assert!(leases.revoke_lease(approved.as_str()));
    assert!(matches!(
        leases.resolve_for_sink(approved.as_str(), &session, &SinkTarget::SudoAskpass),
        Err(VaultError::LeaseNotFound)
    ));

    for bad in ["", "a:b", "{x}", "has space"] {
        assert!(
            matches!(
                leases.mint_lease(&session, bad, SecretSinkPolicy::default(), ttl),
                Err(VaultError::InvalidSecretName(_))
            ),
            "{bad:?}"
        );
    }
    Ok(())
}

/// A small deterministic generator, so a failure can be replayed.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self, below: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) as usize) % below.max(1)
    }
}

/// Every encoded form is redacted, and a stream cut into any chunk sizes gives exactly the
/// result of scrubbing the whole text at once.
#[tokio::test]
async fn chunked_and_streamed_scrubbing_match_whole_text_scrubbing() -> Result<()> {
    let token = "tok_live_9f8e7d6c5b4a";
    let pem = "-----BEGIN-----\nAbCdEf123456\n-----END-----\n";
    let scrubber = Arc::new(SecretScrubber::from_secrets([
        ("api", token),
        ("key", pem),
        ("tiny", "abc12"),
    ])?);
    let b64 = base64::engine::general_purpose::STANDARD;
    let forms = [
        token.to_owned(),
        b64.encode(token),
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(token),
        urlencoding::encode(token).into_owned(),
        hex::encode(token),
        hex::encode_upper(token),
        serde_json::to_string(pem)?.trim_matches('"').to_owned(),
        pem.trim().replace('\n', "\r\n"),
        pem.to_owned(),
    ];
    for form in &forms {
        let scrubbed = scrubber.scrub_str(&format!("<{form}>"));
        assert!(
            scrubbed == "<<REDACTED:api>>" || scrubbed == "<<REDACTED:key>>",
            "{form:?} -> {scrubbed:?}"
        );
    }
    // Shorter than the minimum: kept, so that short words are not redacted everywhere.
    assert!("abc12".len() < MIN_SCRUB_SECRET_LEN);
    assert_eq!(scrubber.scrub_str("abc12"), "abc12");

    let mut text = String::new();
    for (i, form) in forms.iter().enumerate() {
        text.push_str(&format!(
            "line {i}: tok_live_9f8e prefix, then {form} and more\n"
        ));
    }
    text.push_str("ends with half a secret: tok_live_9f8e7d");
    let expected = scrubber.scrub_bytes(text.as_bytes());
    assert!(!String::from_utf8_lossy(&expected).contains(token));

    let mut rng = Lcg(7);
    for round in 0..200 {
        let mut chunker = ChunkScrubber::new(Arc::clone(&scrubber));
        let mut out = Vec::new();
        let bytes = text.as_bytes();
        let mut at = 0;
        while at < bytes.len() {
            let len = 1 + rng.next(if round % 2 == 0 { 8 } else { 64 });
            let end = (at + len).min(bytes.len());
            out.extend(chunker.push(&bytes[at..end]));
            at = end;
        }
        out.extend(chunker.finish());
        assert_eq!(
            String::from_utf8_lossy(&out),
            String::from_utf8_lossy(&expected),
            "round {round}"
        );
    }

    // The same through the async reader and the line reader.
    let mut reader = ScrubbingReader::new(text.as_bytes(), Arc::clone(&scrubber));
    let mut streamed = Vec::new();
    reader.read_to_end(&mut streamed).await?;
    assert_eq!(streamed, expected);

    let mut lines = ScrubbingReader::new(text.as_bytes(), Arc::clone(&scrubber)).into_line_reader();
    let mut joined = String::new();
    while let Some(line) = lines.next_line().await? {
        joined.push_str(&line);
        joined.push('\n');
    }
    let expected_text = String::from_utf8_lossy(&expected).into_owned();
    assert_eq!(
        joined.lines().collect::<Vec<_>>(),
        expected_text.lines().collect::<Vec<_>>()
    );
    Ok(())
}

/// A store whose listing fails while `broken` is set.
#[derive(Default)]
struct FlakyList {
    inner: InMemorySecretStore,
    broken: AtomicBool,
}

impl SecretStore for FlakyList {
    fn put_secret(&self, name: &str, value: Zeroizing<String>) -> Result<(), VaultError> {
        self.inner.put_secret(name, value)
    }
    fn get_secret(&self, name: &str) -> Result<Zeroizing<String>, VaultError> {
        self.inner.get_secret(name)
    }
    fn delete_secret(&self, name: &str) -> Result<(), VaultError> {
        self.inner.delete_secret(name)
    }
    fn list_secret_names(&self) -> Result<Vec<String>, VaultError> {
        if self.broken.load(Ordering::SeqCst) {
            return Err(VaultError::Backend("keychain unavailable".to_owned()));
        }
        self.inner.list_secret_names()
    }
    fn is_locked(&self) -> bool {
        self.inner.is_locked()
    }
}

/// The tracked store's scrubber fails closed: a listing that fails gives a scrubber marked
/// incomplete that is not cached, and a sealed store keeps redacting what was read.
#[test]
fn tracked_store_scrubber_fails_closed() -> Result<()> {
    let backing = Arc::new(FlakyList::default());
    backing.put_secret("api", secret("tok_tracked_value_1"))?;
    let store = TrackedSecretStore::new(Arc::clone(&backing) as Arc<dyn SecretStore>);

    backing.broken.store(true, Ordering::SeqCst);
    let first = store.scrubber();
    let reason = first.incomplete().unwrap_or_default().to_owned();
    assert!(reason.contains("could not be listed"), "{reason}");
    assert!(!Arc::ptr_eq(&first, &store.scrubber()), "not cached");

    backing.broken.store(false, Ordering::SeqCst);
    let complete = store.scrubber();
    assert_eq!(complete.incomplete(), None);
    assert_eq!(
        complete.scrub_str("x tok_tracked_value_1"),
        "x <REDACTED:api>"
    );
    assert!(Arc::ptr_eq(&complete, &store.current()), "cached");

    // Written through the wrapper: redacted from the next scrubber on.
    store.put_secret("late", secret("late_tracked_value"))?;
    assert_eq!(
        store.scrubber().scrub_str("late_tracked_value"),
        "<REDACTED:late>"
    );

    // Sealed: the last scrubber stays in use, writes fail and still mark a change.
    backing.inner.set_locked(true);
    assert!(store.is_locked());
    assert_eq!(
        store
            .scrubber()
            .scrub_str("late_tracked_value tok_tracked_value_1"),
        "<REDACTED:late> <REDACTED:api>"
    );
    assert!(matches!(
        store.put_secret("while_locked", secret("locked_value_9")),
        Err(VaultError::VaultLocked)
    ));
    assert_eq!(store.scrubber().incomplete(), None);

    // A store that was never read gives an empty, complete scrubber while sealed.
    let sealed = Arc::new(InMemorySecretStore::new());
    sealed.put_secret("never_read", secret("never_read_value"))?;
    sealed.set_locked(true);
    let fresh = TrackedSecretStore::new(sealed as Arc<dyn SecretStore>);
    let scrubber = fresh.scrubber();
    assert_eq!(scrubber.incomplete(), None);
    assert_eq!(scrubber.scrub_str("never_read_value"), "never_read_value");
    Ok(())
}
