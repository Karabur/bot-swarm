//! Unsandboxed runner for unit-test harness mocks only.
//!
//! Production always runs agents in the OS kernel sandbox ([`crate::KernelSandboxRunner`]); if
//! none is available, agent runs fail closed. There is no weaker fallback backend.

use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;

use tokio::process::Command;

use crate::policy::{
    BoxFuture, SandboxError, SandboxRunner, SandboxSpec, SandboxedChild, TextScrubber,
};

/// Unsandboxed runner **strictly for unit-test harness mocks**.
///
/// WARNING: Provides **ZERO OS filesystem or network isolation**. Never use in production
/// orchestration; use [`crate::KernelSandboxRunner`] instead.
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

            crate::process_group::spawn_in_own_group(&mut cmd);
            let child = cmd.spawn().map_err(|source| SandboxError::SpawnFailed {
                program: program.display().to_string(),
                source,
            })?;

            Ok(SandboxedChild::from_group_leader(child, scrubber))
        })
    }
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

    /// Starts `sh` that backgrounds a `sleep` and prints the sleep's pid.
    async fn spawn_with_grandchild(
        runner: &DirectUnsandboxedTestRunner,
        dir: &Path,
    ) -> Result<(SandboxedChild, u32)> {
        let spec = SandboxSpec::new(dir);
        let mut child = runner
            .spawn(
                &spec,
                Path::new("/bin/sh"),
                &["-c".to_owned(), "sleep 1000 & echo $!; wait".to_owned()],
                Arc::new(crate::policy::NoopScrubber),
            )
            .await?;
        let mut stdout = child
            .take_stdout()
            .ok_or_else(|| anyhow::anyhow!("missing stdout"))?;
        let line = stdout
            .next_line_scrubbed()
            .await?
            .ok_or_else(|| anyhow::anyhow!("no pid line"))?;
        Ok((child, line.trim().parse()?))
    }

    async fn wait_until_gone(pid: u32) -> bool {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            let pid = libc::pid_t::try_from(pid).unwrap_or(libc::pid_t::MAX);
            // SAFETY: signal 0 only checks that the process exists.
            let alive = unsafe { libc::kill(pid, 0) } == 0;
            if !alive {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        false
    }

    #[tokio::test]
    async fn kill_stops_the_whole_process_group() -> Result<()> {
        let tmp = TempDir::new()?;
        let runner = DirectUnsandboxedTestRunner::new_for_tests();
        let (mut child, grandchild) = spawn_with_grandchild(&runner, tmp.path()).await?;
        assert!(child.process_group().is_some());
        child.kill().await?;
        assert!(
            wait_until_gone(grandchild).await,
            "grandchild {grandchild} survived kill"
        );
        Ok(())
    }

    #[tokio::test]
    async fn dropping_the_handle_stops_the_whole_process_group() -> Result<()> {
        let tmp = TempDir::new()?;
        let runner = DirectUnsandboxedTestRunner::new_for_tests();
        let (child, grandchild) = spawn_with_grandchild(&runner, tmp.path()).await?;
        drop(child);
        assert!(
            wait_until_gone(grandchild).await,
            "grandchild {grandchild} survived drop"
        );
        Ok(())
    }
}
