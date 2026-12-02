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
/// ceiling of a sandbox extension, or involves `sudo`.
pub fn requires_biometric_confirmation(delta: &PermissionDelta, rationale: &str) -> bool {
    !delta.added_exec.is_empty()
        || !delta.added_sandbox.is_empty()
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
    use super::BiometricOutcome;
    use crate::error::Result;
    use std::ffi::{c_char, c_void};
    use std::process::Command;

    // Link LocalAuthentication framework so macOS app bundles carry the framework linkage.
    #[link(name = "LocalAuthentication", kind = "framework")]
    extern "C" {}

    #[link(name = "objc")]
    extern "C" {
        fn objc_getClass(name: *const c_char) -> *mut c_void;
        fn sel_registerName(name: *const c_char) -> *mut c_void;
    }

    fn has_lacontext_class() -> bool {
        // SAFETY: Both C strings are static null-terminated ASCII identifiers.
        unsafe {
            let cls = objc_getClass(c"LAContext".as_ptr());
            let sel = sel_registerName(c"canEvaluatePolicy:error:".as_ptr());
            !cls.is_null() && !sel.is_null()
        }
    }

    pub fn evaluate_device_owner(reason: &str) -> Result<BiometricOutcome> {
        if !has_lacontext_class() {
            return Ok(BiometricOutcome::Unavailable(
                "LAContext unavailable".to_owned(),
            ));
        }

        // Invoke Apple's LocalAuthentication via `/usr/bin/swift` to evaluate `LAContext`
        // without requiring `objc2`/`block2` dependencies in `Cargo.toml`.
        let sanitized_reason = reason.replace(['\\', '"', '\n', '\r'], " ");
        let script = format!(
            "import LocalAuthentication, Foundation\n\
             let ctx = LAContext()\n\
             var err: NSError?\n\
             let policy: LAPolicy = .deviceOwnerAuthentication\n\
             if !ctx.canEvaluatePolicy(policy, error: &err) {{\n\
               fputs(\"UNAVAILABLE:\" + (err?.localizedDescription ?? \"no biometrics\"), stderr)\n\
               exit(2)\n\
             }}\n\
             let sema = DispatchSemaphore(value: 0)\n\
             var ok = false\n\
             var authErr: Error?\n\
             ctx.evaluatePolicy(policy, localizedReason: \"{sanitized_reason}\") {{ success, e in\n\
               ok = success\n\
               authErr = e\n\
               sema.signal()\n\
             }}\n\
             sema.wait()\n\
             if ok {{ exit(0) }} else {{\n\
               fputs(authErr?.localizedDescription ?? \"cancelled\", stderr)\n\
               exit(1)\n\
             }}"
        );

        match Command::new("/usr/bin/swift")
            .args(["-e", &script])
            .output()
        {
            Ok(out) if out.status.success() => Ok(BiometricOutcome::Authenticated),
            Ok(out) if out.status.code() == Some(2) => Ok(BiometricOutcome::Unavailable(
                String::from_utf8_lossy(&out.stderr).trim().to_owned(),
            )),
            Ok(out) => Ok(BiometricOutcome::Failed(
                String::from_utf8_lossy(&out.stderr).trim().to_owned(),
            )),
            Err(err) => Ok(BiometricOutcome::Unavailable(err.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    }
}
