//! Choice of the sandbox runner from the environment (`SEC-U2`, `T2.5`).
//!
//! The kernel sandbox is the default. The separate-user fallback runs only when
//! [`SANDBOX_BACKEND_ENV`] is `separate_user`; it is never picked automatically, not even when
//! no kernel sandbox is available.

use std::path::Path;

use crate::fallback_user_runner::{SeparateUserFallbackRunner, DEFAULT_SUDO_PATH};
use crate::nono_runner::{normalize_backend_choice, KernelSandboxRunner, SANDBOX_BACKEND_ENV};
use crate::policy::SandboxError;

/// Environment variable with the agent user name for the `separate_user` backend.
pub const SANDBOX_USER_ENV: &str = "BOT_SWARM_SANDBOX_USER";

/// Value of [`SANDBOX_BACKEND_ENV`] that selects [`SeparateUserFallbackRunner`].
pub const SEPARATE_USER_BACKEND: &str = "separate_user";

/// The sandbox runner chosen by [`select_sandbox_runner`].
#[derive(Debug)]
pub enum SelectedSandbox {
    /// A kernel sandbox (Seatbelt, `nono`, Landlock).
    Kernel(KernelSandboxRunner),
    /// A separate POSIX user through `sudo -n -u` (explicit opt-in only).
    SeparateUser(SeparateUserFallbackRunner),
}

/// Chooses the sandbox runner from [`SANDBOX_BACKEND_ENV`] and [`SANDBOX_USER_ENV`].
///
/// Blocking: the `separate_user` choice runs `sudo` once to check access. Call it at startup.
pub fn select_sandbox_runner() -> Result<SelectedSandbox, SandboxError> {
    let backend = std::env::var(SANDBOX_BACKEND_ENV).ok();
    let agent_user = std::env::var(SANDBOX_USER_ENV).ok();
    select_sandbox_runner_with(
        backend.as_deref(),
        agent_user.as_deref(),
        Path::new(DEFAULT_SUDO_PATH),
    )
}

/// [`select_sandbox_runner`] with the environment values and the `sudo` path passed in.
///
/// `separate_user` fails closed when the agent user is missing or invalid, when
/// `sudo -n -u <user>` does not work without a password, or when the agent user is root or the
/// user that runs Bot Swarm. Every other value goes to [`KernelSandboxRunner::auto_detect`].
pub fn select_sandbox_runner_with(
    backend: Option<&str>,
    agent_user: Option<&str>,
    sudo_path: &Path,
) -> Result<SelectedSandbox, SandboxError> {
    if normalize_backend_choice(backend).as_deref() != Some(SEPARATE_USER_BACKEND) {
        return KernelSandboxRunner::auto_detect_for(backend).map(SelectedSandbox::Kernel);
    }

    let user = agent_user
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .ok_or_else(|| {
            SandboxError::InvalidSpec(format!(
                "{SANDBOX_BACKEND_ENV}={SEPARATE_USER_BACKEND} needs the agent user name in \
                 {SANDBOX_USER_ENV}"
            ))
        })?;
    let runner = SeparateUserFallbackRunner::new(user)?.with_sudo_path(sudo_path);
    runner.check_sudo_access()?;
    tracing::warn!(
        agent_user = %runner.agent_user(),
        "sandbox backend is a separate user; runs that need kernel rules are refused"
    );
    Ok(SelectedSandbox::SeparateUser(runner))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::{NoopScrubber, SandboxRunner, SandboxSpec};
    use anyhow::Result;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::sync::Arc;
    use tempfile::TempDir;

    /// Writes an executable stand-in for `sudo` that records each call in `calls.log`.
    fn fake_sudo(dir: &TempDir, body: &str) -> Result<PathBuf> {
        let path = dir.path().join("sudo");
        let log = dir.path().join("calls.log");
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n{body}\n",
                log.display()
            ),
        )?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
        Ok(path)
    }

    fn calls(dir: &TempDir) -> String {
        std::fs::read_to_string(dir.path().join("calls.log")).unwrap_or_default()
    }

    fn own_uid() -> Result<String> {
        let out = std::process::Command::new("id").arg("-u").output()?;
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    }

    fn select(
        backend: Option<&str>,
        user: Option<&str>,
        sudo: &Path,
    ) -> Result<SelectedSandbox, SandboxError> {
        select_sandbox_runner_with(backend, user, sudo)
    }

    #[test]
    fn separate_user_is_never_chosen_without_the_explicit_setting() -> Result<()> {
        let dir = TempDir::new()?;
        let sudo = fake_sudo(&dir, "echo 4242")?;
        for backend in [None, Some(""), Some("seatbelt")] {
            let selected = select(backend, Some("bs_agent"), &sudo);
            assert!(
                !matches!(selected, Ok(SelectedSandbox::SeparateUser(_))),
                "backend {backend:?} must not pick the separate user"
            );
        }
        assert_eq!(calls(&dir), "", "sudo must not even be probed");
        Ok(())
    }

    #[test]
    fn separate_user_selected_when_sudo_works_for_another_user() -> Result<()> {
        let dir = TempDir::new()?;
        let sudo = fake_sudo(&dir, "echo 4242")?;
        let selected = select(Some(" Separate_User "), Some(" bs_agent "), &sudo)?;
        let SelectedSandbox::SeparateUser(runner) = selected else {
            anyhow::bail!("expected the separate user runner");
        };
        assert_eq!(runner.agent_user(), "bs_agent");
        assert_eq!(runner.sudo_path(), sudo.as_path());
        assert_eq!(calls(&dir).trim(), "-n -u bs_agent -- id -u");
        Ok(())
    }

    #[test]
    fn separate_user_without_user_name_fails_closed() -> Result<()> {
        let dir = TempDir::new()?;
        let sudo = fake_sudo(&dir, "echo 4242")?;
        for user in [None, Some(""), Some("   ")] {
            let err = select(Some("separate_user"), user, &sudo)
                .err()
                .ok_or_else(|| anyhow::anyhow!("missing user must fail"))?;
            assert!(err.to_string().contains(SANDBOX_USER_ENV), "{err}");
        }
        let err = select(Some("separate_user"), Some("-root"), &sudo)
            .err()
            .ok_or_else(|| anyhow::anyhow!("invalid user must fail"))?;
        assert!(matches!(err, SandboxError::InvalidSpec(_)), "{err}");
        assert_eq!(calls(&dir), "");
        Ok(())
    }

    #[test]
    fn separate_user_fails_closed_when_sudo_needs_a_password() -> Result<()> {
        let dir = TempDir::new()?;
        let sudo = fake_sudo(&dir, "echo 'sudo: a password is required' >&2; exit 1")?;
        let err = select(Some("separate_user"), Some("bs_agent"), &sudo)
            .err()
            .ok_or_else(|| anyhow::anyhow!("sudo failure must fail"))?;
        let msg = err.to_string();
        assert!(msg.contains("sudo -n -u bs_agent"), "{msg}");
        assert!(msg.contains("a password is required"), "{msg}");
        Ok(())
    }

    #[test]
    fn separate_user_refuses_root_and_the_host_user() -> Result<()> {
        let dir = TempDir::new()?;
        let root = fake_sudo(&dir, "echo 0")?;
        let err = select(Some("separate_user"), Some("bs_agent"), &root)
            .err()
            .ok_or_else(|| anyhow::anyhow!("root must be refused"))?;
        assert!(err.to_string().contains("root"), "{err}");

        let same = fake_sudo(&dir, &format!("echo {}", own_uid()?))?;
        let err = select(Some("separate_user"), Some("bs_agent"), &same)
            .err()
            .ok_or_else(|| anyhow::anyhow!("the host user must be refused"))?;
        assert!(err.to_string().contains("separate user"), "{err}");

        let garbage = fake_sudo(&dir, "echo not-a-uid")?;
        assert!(select(Some("separate_user"), Some("bs_agent"), &garbage).is_err());
        Ok(())
    }

    #[test]
    fn unknown_backend_names_the_separate_user_option() {
        if cfg!(target_os = "linux") {
            return;
        }
        let err = select(Some("chroot"), None, Path::new("/nonexistent/sudo"))
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("separate_user"), "{err}");
    }

    #[tokio::test]
    async fn separate_user_runner_refuses_specs_it_cannot_enforce() -> Result<()> {
        let dir = TempDir::new()?;
        let sudo = fake_sudo(&dir, "echo should-not-run")?;
        let runner = SeparateUserFallbackRunner::new("bs_agent")?.with_sudo_path(&sudo);

        let mut offline = SandboxSpec::new(dir.path());
        offline.denied_paths = vec![dir.path().join(".ssh")];
        let mut online = SandboxSpec::new(dir.path());
        online.allow_network = true;

        for (spec, expected) in [
            (&offline, "cannot block the network"),
            (&offline, "cannot enforce the deny list"),
            (&online, "cannot limit Unix sockets"),
        ] {
            let err = runner
                .spawn(spec, Path::new("/bin/echo"), &[], Arc::new(NoopScrubber))
                .await
                .err()
                .ok_or_else(|| anyhow::anyhow!("spec must be refused"))?;
            match err {
                SandboxError::UnsupportedByBackend { backend, gaps } => {
                    assert_eq!(backend, "separate_user_fallback");
                    assert!(gaps.iter().any(|g| g.contains(expected)), "{gaps:?}");
                }
                other => anyhow::bail!("expected UnsupportedByBackend, got {other}"),
            }
        }
        assert_eq!(calls(&dir), "", "a refused spec never reaches sudo");
        Ok(())
    }
}
