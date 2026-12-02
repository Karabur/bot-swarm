//! Sandbox policy specification, scrubbing trait, and async runner abstraction.

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::ExitStatus;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout};

/// Boxed `Send` future alias used so [`SandboxRunner`] remains dyn-compatible.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Redacts sensitive tokens from text before logging, persistence, or UI emission.
///
/// Defined as a minimal trait here so `bs-sandbox` stays decoupled from `bs-vault` at
/// compile time while `bs-core` can plug in `SecretScrubber`.
pub trait TextScrubber: Send + Sync {
    /// Returns `text` with any sensitive values replaced by redaction placeholders.
    fn scrub(&self, text: &str) -> String;
}

/// Default pass-through scrubber used when no secret scrubber is configured.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopScrubber;

impl TextScrubber for NoopScrubber {
    fn scrub(&self, text: &str) -> String {
        text.to_owned()
    }
}

/// Errors returned by [`SandboxRunner`] implementations and child stream handling.
#[derive(Debug, Error)]
pub enum SandboxError {
    /// The provided [`SandboxSpec`] or program invocation is invalid.
    #[error("invalid sandbox specification: {0}")]
    InvalidSpec(String),

    /// A required sandbox wrapper or target executable was not found.
    #[error("required executable not found: {0}")]
    BinaryNotFound(String),

    /// The current host platform does not support the requested kernel sandbox backend.
    #[error("unsupported sandbox platform: {0}")]
    UnsupportedPlatform(String),

    /// Kernel sandbox initialization failed because the process is already inside an outer sandbox.
    #[error("nested sandbox initialization not permitted: {0}")]
    NestedSandboxNotPermitted(String),

    /// Spawning the sandboxed child process failed.
    #[error("failed to spawn sandboxed process `{program}`: {source}")]
    SpawnFailed {
        /// Executable path or name that failed to spawn.
        program: String,
        /// Underlying OS error.
        #[source]
        source: std::io::Error,
    },

    /// Waiting on or killing the sandboxed child process failed.
    #[error("sandboxed child process control failed: {0}")]
    ProcessControl(#[source] std::io::Error),

    /// Underlying I/O error while reading child streams or inspecting paths.
    #[error("sandbox I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Declarative filesystem, network, and environment policy for a sandboxed command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxSpec {
    /// Working directory inside which the command executes.
    pub cwd: PathBuf,
    /// Directories or files granted read-only access.
    pub readable_paths: Vec<PathBuf>,
    /// Directories or files granted read/write access.
    pub writable_paths: Vec<PathBuf>,
    /// Directories or files explicitly denied for both read and write.
    pub denied_paths: Vec<PathBuf>,
    /// Whether outbound/inbound network access is permitted.
    pub allow_network: bool,
    /// Environment variables explicitly supplied to the child process.
    pub env: HashMap<String, String>,
    /// Inherited environment variables removed from the child process (applied before `env`),
    /// e.g. provider credentials of the host shell that must not reach an agent.
    #[serde(default)]
    pub env_remove: Vec<String>,
}

impl SandboxSpec {
    /// Creates a restrictive default [`SandboxSpec`] rooted at `cwd` with network disabled.
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Self {
            cwd: cwd.into(),
            readable_paths: Vec::new(),
            writable_paths: Vec::new(),
            denied_paths: Vec::new(),
            allow_network: false,
            env: HashMap::new(),
            env_remove: Vec::new(),
        }
    }

    /// Returns the standard high-risk user and Bot Swarm paths that must be denied to agents.
    pub fn default_denied_paths(user_home: &Path, bot_swarm_home: &Path) -> Vec<PathBuf> {
        vec![
            user_home.join(".ssh"),
            user_home.join(".aws"),
            user_home.join(".gnupg"),
            user_home.join(".config").join("gh"),
            bot_swarm_home.join("packages"),
            bot_swarm_home.join("vault"),
            bot_swarm_home.join("state.db"),
            bot_swarm_home.join("bots"),
        ]
    }

    /// Serializes this specification as pretty JSON for diagnostics and audit inspection.
    pub fn to_json_pretty(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }
}

/// Generates a unique lowercase ULID identifier suitable for sandbox run correlation.
pub fn new_sandbox_run_id() -> String {
    format!("sbx_{}", ulid::Ulid::new().to_string().to_lowercase())
}

/// Captured exit status and scrubbed standard streams from a finished sandboxed command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxedOutput {
    /// Process exit code, or `None` if terminated by a signal.
    pub exit_code: Option<i32>,
    /// Scrubbed UTF-8-lossy stdout text.
    pub stdout: String,
    /// Scrubbed UTF-8-lossy stderr text.
    pub stderr: String,
}

/// Line-oriented streaming reader that scrubs every line through a [`TextScrubber`].
pub struct ScrubbedReader<R> {
    reader: BufReader<R>,
    scrubber: Arc<dyn TextScrubber>,
    buf: Vec<u8>,
}

impl<R: AsyncRead + Unpin> ScrubbedReader<R> {
    /// Wraps an async byte stream with buffered line-by-line scrubbing.
    pub fn new(inner: R, scrubber: Arc<dyn TextScrubber>) -> Self {
        Self {
            reader: BufReader::new(inner),
            scrubber,
            buf: Vec::new(),
        }
    }

    /// Reads the next chunk up to `\n` (or EOF) and returns it scrubbed, or `None` on EOF.
    pub async fn next_line_scrubbed(&mut self) -> Result<Option<String>, SandboxError> {
        self.buf.clear();
        let bytes_read = self.reader.read_until(b'\n', &mut self.buf).await?;
        if bytes_read == 0 {
            return Ok(None);
        }
        let raw = String::from_utf8_lossy(&self.buf);
        Ok(Some(self.scrubber.scrub(&raw)))
    }

    /// Drains the entire remaining stream and returns the concatenated scrubbed output.
    pub async fn read_all_scrubbed(&mut self) -> Result<String, SandboxError> {
        let mut out = String::new();
        while let Some(chunk) = self.next_line_scrubbed().await? {
            out.push_str(&chunk);
        }
        Ok(out)
    }
}

/// Handle to a running sandboxed child process with scrubbed `stdout` and `stderr` readers.
pub struct SandboxedChild {
    child: Child,
    stdout: Option<ScrubbedReader<ChildStdout>>,
    stderr: Option<ScrubbedReader<ChildStderr>>,
    /// Resources that must outlive the child (e.g. a per-run `nono` profile file).
    keep_alive: Vec<Box<dyn std::any::Any + Send + Sync>>,
}

impl SandboxedChild {
    /// Wraps a spawned `tokio::process::Child`, attaching `scrubber` to its `stdout` and `stderr`.
    pub fn from_child(mut child: Child, scrubber: Arc<dyn TextScrubber>) -> Self {
        let stdout = child
            .stdout
            .take()
            .map(|s| ScrubbedReader::new(s, Arc::clone(&scrubber)));
        let stderr = child
            .stderr
            .take()
            .map(|s| ScrubbedReader::new(s, scrubber));
        Self {
            child,
            stdout,
            stderr,
            keep_alive: Vec::new(),
        }
    }

    /// Keeps `resource` alive until this handle is dropped (after the child is waited on).
    pub fn keep_alive(&mut self, resource: Box<dyn std::any::Any + Send + Sync>) {
        self.keep_alive.push(resource);
    }

    /// Returns the OS process ID if the child has not yet been reaped.
    pub fn id(&self) -> Option<u32> {
        self.child.id()
    }

    /// Takes ownership of the child's stdin pipe if configured as piped.
    pub fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.child.stdin.take()
    }

    /// Takes ownership of the scrubbed stdout stream reader.
    pub fn take_stdout(&mut self) -> Option<ScrubbedReader<ChildStdout>> {
        self.stdout.take()
    }

    /// Takes ownership of the scrubbed stderr stream reader.
    pub fn take_stderr(&mut self) -> Option<ScrubbedReader<ChildStderr>> {
        self.stderr.take()
    }

    /// Waits for the child process to exit and returns its raw `ExitStatus`.
    pub async fn wait(&mut self) -> Result<ExitStatus, SandboxError> {
        self.child
            .wait()
            .await
            .map_err(SandboxError::ProcessControl)
    }

    /// Terminates the child process forcefully.
    pub async fn kill(&mut self) -> Result<(), SandboxError> {
        self.child
            .kill()
            .await
            .map_err(SandboxError::ProcessControl)
    }

    /// Drains scrubbed `stdout` and `stderr` concurrently and waits for the child to exit.
    pub async fn wait_with_output(mut self) -> Result<SandboxedOutput, SandboxError> {
        // Close stdin so children reading until EOF do not hang waiting on an unused pipe.
        drop(self.child.stdin.take());
        let stdout_fut = async {
            match self.stdout.take() {
                Some(mut reader) => reader.read_all_scrubbed().await,
                None => Ok(String::new()),
            }
        };
        let stderr_fut = async {
            match self.stderr.take() {
                Some(mut reader) => reader.read_all_scrubbed().await,
                None => Ok(String::new()),
            }
        };

        let (stdout, stderr) = tokio::try_join!(stdout_fut, stderr_fut)?;
        let status = self
            .child
            .wait()
            .await
            .map_err(SandboxError::ProcessControl)?;
        Ok(SandboxedOutput {
            exit_code: status.code(),
            stdout,
            stderr,
        })
    }
}

/// Executes commands inside an OS-enforced or fallback isolation boundary.
pub trait SandboxRunner: Send + Sync {
    /// Human-readable backend identifier (e.g. `"nono"`, `"macos_seatbelt"`, `"separate_user_fallback"`).
    fn name(&self) -> &'static str;

    /// Spawns `program` with `args` under `spec`, wrapping child streams in `scrubber`.
    fn spawn<'a>(
        &'a self,
        spec: &'a SandboxSpec,
        program: &'a Path,
        args: &'a [String],
        scrubber: Arc<dyn TextScrubber>,
    ) -> BoxFuture<'a, Result<SandboxedChild, SandboxError>>;

    /// Runs `program` to completion under `spec` and returns captured, scrubbed output.
    fn run_captured<'a>(
        &'a self,
        spec: &'a SandboxSpec,
        program: &'a Path,
        args: &'a [String],
        scrubber: Arc<dyn TextScrubber>,
    ) -> BoxFuture<'a, Result<SandboxedOutput, SandboxError>> {
        Box::pin(async move {
            let child = self.spawn(spec, program, args, scrubber).await?;
            child.wait_with_output().await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;

    struct StaticRedactor {
        secret: String,
    }

    impl TextScrubber for StaticRedactor {
        fn scrub(&self, text: &str) -> String {
            text.replace(&self.secret, "<REDACTED:test>")
        }
    }

    #[tokio::test]
    async fn scrubbed_reader_redacts_across_lines_and_without_trailing_newline() -> Result<()> {
        let data = b"hello sk_secret_123\nsecond line\npartial sk_secret_123";
        let scrubber: Arc<dyn TextScrubber> = Arc::new(StaticRedactor {
            secret: "sk_secret_123".to_owned(),
        });
        let mut reader = ScrubbedReader::new(&data[..], scrubber);
        let out = reader.read_all_scrubbed().await?;
        assert!(!out.contains("sk_secret_123"));
        assert_eq!(
            out,
            "hello <REDACTED:test>\nsecond line\npartial <REDACTED:test>"
        );
        Ok(())
    }

    #[test]
    fn default_denied_paths_cover_sensitive_locations() -> Result<()> {
        let paths = SandboxSpec::default_denied_paths(
            Path::new("/Users/tester"),
            Path::new("/Users/tester/.bot-swarm"),
        );
        assert!(paths.contains(&PathBuf::from("/Users/tester/.ssh")));
        assert!(paths.contains(&PathBuf::from("/Users/tester/.aws")));
        assert!(paths.contains(&PathBuf::from("/Users/tester/.gnupg")));
        assert!(paths.contains(&PathBuf::from("/Users/tester/.bot-swarm/packages")));
        assert!(paths.contains(&PathBuf::from("/Users/tester/.bot-swarm/vault")));
        assert!(paths.contains(&PathBuf::from("/Users/tester/.bot-swarm/bots")));

        let spec = SandboxSpec::new("/tmp/workspace");
        let json = spec.to_json_pretty()?;
        assert!(json.contains("/tmp/workspace"));
        assert!(new_sandbox_run_id().starts_with("sbx_"));
        Ok(())
    }
}
