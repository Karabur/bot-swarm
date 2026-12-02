//! Biometric (macOS TouchID `LAContext`) verification helper for high-risk approvals (`T6.4`).

use crate::error::Result;
use bs_plugins::PermissionDelta;

/// Result of a biometric confirmation check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BiometricOutcome {
    /// User authenticated via TouchID / device owner credentials.
    Authenticated,
    /// User cancelled or biometric check failed.
    Failed(String),
    /// Biometric hardware/policy unavailable (e.g., headless CI or no TouchID sensor).
    Unavailable(String),
}

/// Abstract biometric verifier trait so tests use [`MockBiometricVerifier`] without OS prompts.
pub trait BiometricVerifier: Send + Sync {
    /// Requests biometric confirmation for `reason`.
    fn verify_approval(&self, reason: &str) -> Result<BiometricOutcome>;
}

/// Deterministic mock [`BiometricVerifier`] for automated tests.
#[derive(Debug, Clone)]
pub struct MockBiometricVerifier {
    pub outcome: BiometricOutcome,
}

impl MockBiometricVerifier {
    /// Creates a mock verifier that always succeeds.
    pub fn allow() -> Self {
        Self {
            outcome: BiometricOutcome::Authenticated,
        }
    }

    /// Creates a mock verifier that always rejects with `reason`.
    pub fn deny(reason: impl Into<String>) -> Self {
        Self {
            outcome: BiometricOutcome::Failed(reason.into()),
        }
    }
}

impl BiometricVerifier for MockBiometricVerifier {
    fn verify_approval(&self, _reason: &str) -> Result<BiometricOutcome> {
        Ok(self.outcome.clone())
    }
}

/// Pure policy helper returning `true` when an approval adds `exec` permissions, widens the
/// ceiling of a sandbox extension, gives a plugin a Bot secret, or involves `sudo`.
pub fn requires_biometric_confirmation(delta: &PermissionDelta, rationale: &str) -> bool {
    !delta.added_exec.is_empty()
        || !delta.added_sandbox.is_empty()
        || !delta.added_secrets.is_empty()
        || rationale.to_ascii_lowercase().contains("sudo")
}

/// Production macOS TouchID verifier backed by `LocalAuthentication` (`LAContext`).
#[derive(Debug, Default, Clone, Copy)]
pub struct MacOsTouchIdVerifier;

impl BiometricVerifier for MacOsTouchIdVerifier {
    fn verify_approval(&self, reason: &str) -> Result<BiometricOutcome> {
        #[cfg(target_os = "macos")]
        {
            macos_lacontext::evaluate_device_owner(reason)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = reason;
            Ok(BiometricOutcome::Unavailable(
                "TouchID is only available on macOS".to_owned(),
            ))
        }
    }
}

#[cfg(target_os = "macos")]
mod macos_lacontext {
    //! `LAContext` called in-process through `objc2` (no Swift toolchain needed at run time).

    use super::BiometricOutcome;
    use crate::error::Result;
    use block2::RcBlock;
    use objc2::runtime::Bool;
    use objc2_foundation::{NSError, NSString};
    use objc2_local_authentication::{LAContext, LAPolicy};
    use std::sync::mpsc;
    use std::time::Duration;

    /// How long the system prompt may stay open before the approval counts as failed.
    const PROMPT_TIMEOUT: Duration = Duration::from_secs(120);

    /// `None` when the device-owner policy can be evaluated, else the system's reason. Shows no
    /// prompt.
    pub fn unavailable_reason() -> Option<String> {
        // SAFETY: plain `LAContext` construction and a policy check; no UI.
        let context = unsafe { LAContext::new() };
        unsafe { context.canEvaluatePolicy_error(LAPolicy::DeviceOwnerAuthentication) }
            .err()
            .map(|err| err.localizedDescription().to_string())
    }

    pub fn evaluate_device_owner(reason: &str) -> Result<BiometricOutcome> {
        if let Some(reason) = unavailable_reason() {
            return Ok(BiometricOutcome::Unavailable(reason));
        }
        // Touch ID, or the account password when Touch ID is not available.
        let policy = LAPolicy::DeviceOwnerAuthentication;
        // SAFETY: plain `LAContext` construction; the object lives until this function returns.
        let context = unsafe { LAContext::new() };

        let (tx, rx) = mpsc::channel::<std::result::Result<(), String>>();
        let reply = RcBlock::new(move |success: Bool, error: *mut NSError| {
            let outcome = if success.as_bool() {
                Ok(())
            } else if error.is_null() {
                Err("cancelled".to_owned())
            } else {
                // SAFETY: LocalAuthentication passes a valid NSError when it fails.
                Err(unsafe { &*error }.localizedDescription().to_string())
            };
            let _ = tx.send(outcome);
        });
        let localized_reason = NSString::from_str(reason);
        // SAFETY: the context, reason and reply block are valid for the call; the framework
        // copies the block and calls it once on its own queue.
        unsafe {
            context.evaluatePolicy_localizedReason_reply(policy, &localized_reason, &reply);
        }
        Ok(match rx.recv_timeout(PROMPT_TIMEOUT) {
            Ok(Ok(())) => BiometricOutcome::Authenticated,
            Ok(Err(message)) => BiometricOutcome::Failed(message),
            Err(_) => {
                // SAFETY: valid context; ends a prompt that is still open.
                unsafe { context.invalidate() };
                BiometricOutcome::Failed("the confirmation timed out".to_owned())
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Loads LocalAuthentication through objc2 and asks whether the policy can be evaluated.
    /// No prompt is shown. Either answer is fine; a crash or link error is not.
    #[cfg(target_os = "macos")]
    #[test]
    fn local_authentication_binding_answers_without_a_prompt() {
        let reason = super::macos_lacontext::unavailable_reason();
        if let Some(reason) = reason {
            assert!(!reason.is_empty());
        }
    }

    #[test]
    fn biometric_requirement_triggers_on_exec_or_sudo() {
        let clean = PermissionDelta::default();
        assert!(!requires_biometric_confirmation(&clean, "Adjust CSS color"));
        assert!(requires_biometric_confirmation(
            &clean,
            "Run sudo installer"
        ));

        let exec_delta = PermissionDelta {
            added_exec: vec!["/usr/bin/make".to_owned()],
            ..Default::default()
        };
        assert!(requires_biometric_confirmation(
            &exec_delta,
            "Add build tool"
        ));

        let secret_delta = PermissionDelta {
            added_secrets: vec!["linear".to_owned()],
            ..Default::default()
        };
        assert!(requires_biometric_confirmation(
            &secret_delta,
            "Use the Linear key"
        ));
    }
}
