//! Fallback separate-POSIX-user runner (`sudo -n -u`) and unsandboxed test-harness mock runner.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use tokio::process::Command;

use crate::policy::{
    BackendCapabilities, BoxFuture, SandboxError, SandboxRunner, SandboxSpec, SandboxedChild,
    TextScrubber,
};

/// Default location of `sudo` on macOS and Linux.
pub const DEFAULT_SUDO_PATH: &str = "/usr/bin/sudo";

/// Fallback isolation runner executing commands under a dedicated unprivileged POSIX user
/// via `sudo -n -u <agent_user>`.
///
/// Chosen only explicitly (`BOT_SWARM_SANDBOX_BACKEND=separate_user`, see
/// [`crate::select_sandbox_runner`]), never by auto-detection. It enforces no kernel rule
/// ([`BackendCapabilities::NONE`]), so [`SandboxRunner::spawn`] refuses every spec that needs
/// one: a blocked network, a deny list, Unix socket or host service filtering.
#[derive(Debug, Clone)]
pub struct SeparateUserFallbackRunner {
    agent_user: String,
    sudo_path: PathBuf,
}

impl SeparateUserFallbackRunner {
    /// Creates a fallback runner targeting `agent_user` using `/usr/bin/sudo`.
    pub fn new(agent_user: impl Into<String>) -> Result<Self, SandboxError> {
        let user = agent_user.into();
        validate_posix_username(&user)?;
        Ok(Self {
            agent_user: user,
            sudo_path: PathBuf::from(DEFAULT_SUDO_PATH),
        })
    }

    /// Overrides the `sudo` binary path (useful for unit tests or non-standard prefixes).
    pub fn with_sudo_path(mut self, sudo_path: impl Into<PathBuf>) -> Self {
        self.sudo_path = sudo_path.into();
        self
    }

    /// Returns the configured unprivileged target user name.
    pub fn agent_user(&self) -> &str {
        &self.agent_user
    }

    /// Returns the configured `sudo` executable path.
    pub fn sudo_path(&self) -> &Path {
        &self.sudo_path
    }

    /// Checks that this process can run commands as the agent user without a password, and that
    /// the agent user is a different, unprivileged user.
    ///
    /// Runs `sudo -n -u <agent_user> -- id -u` once. Blocking: call it at startup, not on an
    /// async worker thread in a hot path.
    pub fn check_sudo_access(&self) -> Result<(), SandboxError> {
        let user = &self.agent_user;
        let output = std::process::Command::new(&self.sudo_path)
            .args(["-n", "-u", user, "--", "id", "-u"])
            .stdin(Stdio::null())
            .output()
            .map_err(|source| SandboxError::SpawnFailed {
                program: self.sudo_path.display().to_string(),
                source,
            })?;
        if !output.status.success() {
            return Err(SandboxError::UnsupportedPlatform(format!(
                "`sudo -n -u {user}` does not work (exit {:?}): {}. Allow this user to run \
                 commands as `{user}` without a password",
                output.status.code(),
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        let agent_uid = parse_uid(&output.stdout).ok_or_else(|| {
            SandboxError::UnsupportedPlatform(format!(
                "`sudo -n -u {user} -- id -u` printed no user ID"
            ))
        })?;
        if agent_uid == 0 {
            return Err(SandboxError::InvalidSpec(format!(
                "agent user `{user}` is root; use an unprivileged user"
            )));
        }
        let own = std::process::Command::new("id")
            .arg("-u")
            .stdin(Stdio::null())
            .output()
            .map_err(|source| SandboxError::SpawnFailed {
                program: "id".to_owned(),
                source,
            })?;
        let own_uid = parse_uid(&own.stdout).ok_or_else(|| {
            SandboxError::UnsupportedPlatform("`id -u` printed no user ID".to_owned())
        })?;
        if agent_uid == own_uid {
            return Err(SandboxError::InvalidSpec(format!(
                "agent user `{user}` is the user that runs Bot Swarm; use a separate user"
            )));
        }
        Ok(())
    }

    /// Constructs the exact `sudo` argument vector (`-n -u <agent_user> -- <program> <args...>`).
    pub fn build_sudo_args(
        &self,
        spec: &SandboxSpec,
        program: &Path,
        args: &[String],
    ) -> Result<Vec<String>, SandboxError> {
        if spec.cwd.as_os_str().is_empty() {
            return Err(SandboxError::InvalidSpec(
                "SandboxSpec.cwd cannot be empty".to_owned(),
            ));
        }
        if program.as_os_str().is_empty() {
            return Err(SandboxError::InvalidSpec(
                "target program path cannot be empty".to_owned(),
            ));
        }

        let mut sudo_args = Vec::with_capacity(5 + args.len());
        sudo_args.push("-n".to_owned());
        sudo_args.push("-u".to_owned());
        sudo_args.push(self.agent_user.clone());
        sudo_args.push("--".to_owned());
        sudo_args.push(program.to_string_lossy().into_owned());
        sudo_args.extend(args.iter().cloned());
        Ok(sudo_args)
    }
}

impl SandboxRunner for SeparateUserFallbackRunner {
    fn name(&self) -> &'static str {
        "separate_user_fallback"
    }

    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities::NONE
    }

    fn spawn<'a>(
        &'a self,
        spec: &'a SandboxSpec,
        program: &'a Path,
        args: &'a [String],
        scrubber: Arc<dyn TextScrubber>,
    ) -> BoxFuture<'a, Result<SandboxedChild, SandboxError>> {
        Box::pin(async move {
            // Fail closed on every platform: a separate user never runs with a weaker policy.
            let gaps = self.capabilities().gaps(spec);
            if !gaps.is_empty() {
                return Err(SandboxError::UnsupportedByBackend {
                    backend: self.name(),
                    gaps,
                });
            }
            let sudo_args = self.build_sudo_args(spec, program, args)?;
            let mut cmd = Command::new(&self.sudo_path);
            if spec.clear_env {
                cmd.env_clear();
            }
            for key in &spec.env_remove {
                cmd.env_remove(key);
            }
            cmd.args(&sudo_args)
                .current_dir(&spec.cwd)
                .envs(&spec.env)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());

            tracing::debug!(
                agent_user = %self.agent_user,
                sudo = %self.sudo_path.display(),
                cwd = %spec.cwd.display(),
                "spawning fallback user-isolated child process"
            );

            let child = cmd.spawn().map_err(|source| SandboxError::SpawnFailed {
                program: self.sudo_path.display().to_string(),
                source,
            })?;

            Ok(SandboxedChild::from_child(child, scrubber))
        })
    }
}

/// Unsandboxed runner **strictly for unit-test harness mocks**.
///
/// WARNING: Provides **ZERO OS filesystem or network isolation**. Never use in production
/// orchestration; use [`crate::KernelSandboxRunner`] or [`SeparateUserFallbackRunner`] instead.
#[derive(Debug, Clone, Copy)]
pub struct DirectUnsandboxedTestRunner {
    _private: (),
}

impl DirectUnsandboxedTestRunner {
    /// Constructs an unsandboxed runner exclusively for unit-test harness mocks.
    pub fn new_for_tests() -> Self {
        tracing::warn!(
            "DirectUnsandboxedTestRunner provides NO OS isolation; for unit-test harness mocks only"
        );
        Self { _private: () }
    }
}

impl SandboxRunner for DirectUnsandboxedTestRunner {
    fn name(&self) -> &'static str {
        "direct_unsandboxed_test"
    }

    fn spawn<'a>(
        &'a self,
        spec: &'a SandboxSpec,
        program: &'a Path,
        args: &'a [String],
        scrubber: Arc<dyn TextScrubber>,
    ) -> BoxFuture<'a, Result<SandboxedChild, SandboxError>> {
        Box::pin(async move {
            if spec.cwd.as_os_str().is_empty() {
                return Err(SandboxError::InvalidSpec(
                    "SandboxSpec.cwd cannot be empty".to_owned(),
                ));
            }
            if program.as_os_str().is_empty() {
                return Err(SandboxError::InvalidSpec(
                    "target program path cannot be empty".to_owned(),
                ));
            }

            let mut cmd = Command::new(program);
            if spec.clear_env {
                cmd.env_clear();
            }
            for key in &spec.env_remove {
                cmd.env_remove(key);
            }
            cmd.args(args)
                .current_dir(&spec.cwd)
                .envs(&spec.env)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());

            let child = cmd.spawn().map_err(|source| SandboxError::SpawnFailed {
                program: program.display().to_string(),
                source,
            })?;

            Ok(SandboxedChild::from_child(child, scrubber))
        })
    }
}

fn parse_uid(stdout: &[u8]) -> Option<u32> {
    String::from_utf8_lossy(stdout).trim().parse().ok()
}

fn validate_posix_username(user: &str) -> Result<(), SandboxError> {
    if user.is_empty() {
        return Err(SandboxError::InvalidSpec(
            "agent_user cannot be empty".to_owned(),
        ));
    }
    if user.starts_with('-') {
        return Err(SandboxError::InvalidSpec(format!(
            "agent_user `{user}` cannot start with `-`"
        )));
    }
    let valid = user
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'));
    if !valid {
        return Err(SandboxError::InvalidSpec(format!(
            "agent_user `{user}` contains invalid characters"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use tempfile::TempDir;

    struct MaskSecret(&'static str);

    impl TextScrubber for MaskSecret {
        fn scrub(&self, text: &str) -> String {
            text.replace(self.0, "<REDACTED>")
        }
    }

    #[test]
    fn separate_user_runner_validates_username_and_builds_sudo_args() -> Result<()> {
        assert!(SeparateUserFallbackRunner::new("").is_err());
        assert!(SeparateUserFallbackRunner::new("-root").is_err());
        assert!(SeparateUserFallbackRunner::new("bot user").is_err());

        let runner = SeparateUserFallbackRunner::new("bs_agent_1")?;
        let spec = SandboxSpec::new("/tmp");
        let args = runner.build_sudo_args(
            &spec,
            Path::new("/usr/bin/git"),
            &["status".to_owned(), "--short".to_owned()],
        )?;
        assert_eq!(
            args,
            vec![
                "-n",
                "-u",
                "bs_agent_1",
                "--",
                "/usr/bin/git",
                "status",
                "--short"
            ]
        );
        Ok(())
    }

    #[tokio::test]
    async fn direct_unsandboxed_test_runner_captures_and_scrubs_output() -> Result<()> {
        let tmp = TempDir::new()?;
        let mut spec = SandboxSpec::new(tmp.path());
        spec.env
            .insert("TEST_TOKEN".to_owned(), "super_secret_val".to_owned());

        let runner = DirectUnsandboxedTestRunner::new_for_tests();
        let scrubber: Arc<dyn TextScrubber> = Arc::new(MaskSecret("super_secret_val"));
        let out = runner
            .run_captured(
                &spec,
                Path::new("/bin/sh"),
                &[
                    "-c".to_owned(),
                    "printf 'out=%s\n' \"$TEST_TOKEN\"; printf 'err=%s\n' \"$TEST_TOKEN\" >&2"
                        .to_owned(),
                ],
                scrubber,
            )
            .await?;

        assert_eq!(out.exit_code, Some(0));
        assert_eq!(out.stdout, "out=<REDACTED>\n");
        assert_eq!(out.stderr, "err=<REDACTED>\n");
        Ok(())
    }

    #[tokio::test]
    async fn direct_unsandboxed_test_runner_streams_scrubbed_lines() -> Result<()> {
        let tmp = TempDir::new()?;
        let spec = SandboxSpec::new(tmp.path());
        let runner = DirectUnsandboxedTestRunner::new_for_tests();
        let scrubber: Arc<dyn TextScrubber> = Arc::new(MaskSecret("secret_xyz"));

        let mut child = runner
            .spawn(
                &spec,
                Path::new("/bin/sh"),
                &[
                    "-c".to_owned(),
                    "printf 'line1 secret_xyz\nline2 clean\n'".to_owned(),
                ],
                scrubber,
            )
            .await?;

        let mut stdout = child
            .take_stdout()
            .ok_or_else(|| anyhow::anyhow!("missing stdout"))?;
        assert_eq!(
            stdout.next_line_scrubbed().await?,
            Some("line1 <REDACTED>\n".to_owned())
        );
        assert_eq!(
            stdout.next_line_scrubbed().await?,
            Some("line2 clean\n".to_owned())
        );
        assert_eq!(stdout.next_line_scrubbed().await?, None);

        let status = child.wait().await?;
        assert!(status.success());
        Ok(())
    }

    #[tokio::test]
    async fn env_remove_strips_inherited_variables_before_spec_env() -> Result<()> {
        let tmp = TempDir::new()?;
        let runner = DirectUnsandboxedTestRunner::new_for_tests();
        let mut spec = SandboxSpec::new(tmp.path());
        // `HOME` and `PATH` are always inherited from the test process.
        spec.env_remove = vec!["HOME".to_owned(), "PATH".to_owned()];
        spec.env
            .insert("PATH".to_owned(), "/usr/bin:/bin".to_owned());
        let output = runner
            .run_captured(
                &spec,
                Path::new("/usr/bin/env"),
                &[],
                Arc::new(crate::policy::NoopScrubber),
            )
            .await?;
        assert!(
            !output.stdout.lines().any(|l| l.starts_with("HOME=")),
            "{}",
            output.stdout
        );
        assert!(
            output.stdout.lines().any(|l| l == "PATH=/usr/bin:/bin"),
            "{}",
            output.stdout
        );
        Ok(())
    }
}
