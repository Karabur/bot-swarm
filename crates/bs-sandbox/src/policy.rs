//! Sandbox policy specification, scrubbing trait, and async runner abstraction.

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::ExitStatus;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};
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

    /// A byte-level scrubber for one output stream, which finds a secret split across reads
    /// and lines (a PEM key, say). `None` (the default) scrubs line by line with
    /// [`Self::scrub`] only.
    fn stream(&self) -> Option<Box<dyn StreamScrubber>> {
        None
    }
}

/// Scrubs one byte stream that arrives in chunks (see [`TextScrubber::stream`]).
pub trait StreamScrubber: Send {
    /// Adds `chunk` and returns the scrubbed bytes that are safe to pass on now.
    fn push(&mut self, chunk: &[u8]) -> Vec<u8>;
    /// Ends the stream and returns the scrubbed bytes that were held back.
    fn finish(&mut self) -> Vec<u8>;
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

    /// The backend cannot enforce part of the [`SandboxSpec`]; the run is refused (fail closed).
    #[error("sandbox backend `{backend}` cannot enforce this policy: {}", gaps.join("; "))]
    UnsupportedByBackend {
        /// Backend name ([`SandboxRunner::name`]).
        backend: &'static str,
        /// One human-readable line per rule the backend cannot enforce.
        gaps: Vec<String>,
    },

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
    /// Start the child with an empty environment: only `env` is passed, nothing is inherited.
    #[serde(default)]
    pub clear_env: bool,
    /// `AF_UNIX` sockets the child may connect to. Every other socket is denied, even when
    /// `allow_network` is true (the Docker socket and the user's ssh-agent are such sockets).
    #[serde(default)]
    pub unix_socket_connect: Vec<PathBuf>,
    /// Directories in which the child may create and use its own `AF_UNIX` sockets.
    #[serde(default)]
    pub unix_socket_dirs: Vec<PathBuf>,
    /// Paths the child may read but never write, even inside a writable path.
    #[serde(default)]
    pub write_denied_paths: Vec<PathBuf>,
    /// Host services the child may use. All are off by default.
    #[serde(default)]
    pub host_services: HostServices,
    /// With `allow_network`: limit IP traffic to the loopback interface. The child reaches
    /// other hosts only through a proxy that listens there. Name lookups are closed too.
    #[serde(default)]
    pub local_network_only: bool,
    /// With `local_network_only`: the loopback TCP ports the child may use (the session
    /// gateway, a local service the user granted). Every other loopback port stays closed, so
    /// local databases, dev servers and other services of the user are not reachable.
    #[serde(default)]
    pub loopback_ports: Vec<u16>,
}

/// Host services outside the filesystem and the network that a sandboxed child may use.
///
/// Backend-neutral: Seatbelt maps each switch to mach-service rules; other backends map them
/// their own way or report that they cannot ([`BackendCapabilities::filters_host_services`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostServices {
    /// Read and write the user's clipboard.
    #[serde(default)]
    pub clipboard: bool,
    /// Talk to the user's Keychain / security daemon.
    #[serde(default)]
    pub keychain: bool,
}

impl HostServices {
    /// Every host service allowed (the behaviour before host services were filtered).
    pub const ALL: Self = Self {
        clipboard: true,
        keychain: true,
    };
}

/// What a sandbox backend can enforce beyond plain read/write path grants.
///
/// A backend must refuse a [`SandboxSpec`] that needs a rule it cannot enforce
/// ([`BackendCapabilities::gaps`]); silently running with a weaker policy is never acceptable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackendCapabilities {
    /// Limits `AF_UNIX` connections to the listed sockets while the network is open.
    pub filters_unix_sockets: bool,
    /// Enforces [`SandboxSpec::host_services`].
    pub filters_host_services: bool,
    /// Enforces [`SandboxSpec::write_denied_paths`] inside writable paths.
    pub write_denies_inside_grants: bool,
    /// Can limit IP traffic to the loopback interface.
    pub limits_network_to_loopback: bool,
    /// Can block the network when [`SandboxSpec::allow_network`] is false.
    pub blocks_network: bool,
    /// Enforces [`SandboxSpec::denied_paths`].
    pub enforces_deny_list: bool,
}

impl BackendCapabilities {
    /// Every rule of [`SandboxSpec`] is enforced.
    pub const FULL: Self = Self {
        filters_unix_sockets: true,
        filters_host_services: true,
        write_denies_inside_grants: true,
        limits_network_to_loopback: true,
        blocks_network: true,
        enforces_deny_list: true,
    };
    /// Only path grants, the deny list and the network on/off switch are enforced.
    pub const BASIC: Self = Self {
        filters_unix_sockets: false,
        filters_host_services: false,
        write_denies_inside_grants: false,
        limits_network_to_loopback: false,
        blocks_network: true,
        enforces_deny_list: true,
    };
    /// No kernel rule is enforced. A separate POSIX user only changes the user ID: file access
    /// follows that user's permissions, and the network is always open.
    pub const NONE: Self = Self {
        filters_unix_sockets: false,
        filters_host_services: false,
        write_denies_inside_grants: false,
        limits_network_to_loopback: false,
        blocks_network: false,
        enforces_deny_list: false,
    };

    /// Rules of `spec` that this backend cannot enforce (empty when the spec is fully covered).
    pub fn gaps(&self, spec: &SandboxSpec) -> Vec<String> {
        let mut gaps = Vec::new();
        if !spec.allow_network && !self.blocks_network {
            gaps.push("cannot block the network".to_owned());
        }
        if !spec.denied_paths.is_empty() && !self.enforces_deny_list {
            gaps.push("cannot enforce the deny list (`~/.ssh`, Bot Swarm state)".to_owned());
        }
        if spec.allow_network && !self.filters_unix_sockets {
            gaps.push(
                "cannot limit Unix sockets while the network is open (Docker socket, ssh-agent)"
                    .to_owned(),
            );
        }
        if spec.host_services != HostServices::ALL && !self.filters_host_services {
            gaps.push("cannot block host services (clipboard, Keychain)".to_owned());
        }
        if !spec.write_denied_paths.is_empty() && !self.write_denies_inside_grants {
            gaps.push("cannot make a path read-only inside a writable path".to_owned());
        }
        if spec.allow_network && spec.local_network_only && !self.limits_network_to_loopback {
            gaps.push("cannot limit the network to the loopback interface (proxy mode)".to_owned());
        }
        gaps
    }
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
            clear_env: false,
            unix_socket_connect: Vec::new(),
            unix_socket_dirs: Vec::new(),
            write_denied_paths: Vec::new(),
            host_services: HostServices::default(),
            local_network_only: false,
            loopback_ports: Vec::new(),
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
            bot_swarm_home.join("browsers"),
        ]
    }

    /// Returns the standard high-risk user and Bot Swarm paths that must be denied to the
    /// OS-sandboxed browser sibling process.
    ///
    /// Unlike [`Self::default_denied_paths`] (which denies the entire `browsers/` tree to Bots so
    /// agents can never touch browser storage directly), the browser process needs read-only
    /// access to its managed runtime under `browsers/runtimes/` and read-write access to its own
    /// active profile under `browsers/active/<profile_id>/`. Sealed envelopes (`browsers/profiles`)
    /// and every other Bot Swarm tree remain denied.
    pub fn default_browser_denied_paths(
        user_home: Option<&Path>,
        bot_swarm_home: &Path,
    ) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        if let Some(home) = user_home {
            paths.extend([
                home.join(".ssh"),
                home.join(".aws"),
                home.join(".gnupg"),
                home.join(".config").join("gh"),
            ]);
        }
        paths.extend([
            bot_swarm_home.join("packages"),
            bot_swarm_home.join("vault"),
            bot_swarm_home.join("state.db"),
            bot_swarm_home.join("state.db-wal"),
            bot_swarm_home.join("state.db-shm"),
            bot_swarm_home.join("node.json"),
            bot_swarm_home.join("run"),
            bot_swarm_home.join("bots"),
            bot_swarm_home.join("projects"),
            bot_swarm_home.join("workdir"),
            bot_swarm_home.join("browsers").join("profiles"),
        ]);
        paths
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

/// Line-oriented streaming reader that scrubs a child's output through a [`TextScrubber`].
///
/// When the scrubber offers a [`StreamScrubber`], the raw bytes are scrubbed before they are
/// split into lines or decoded, so a secret that spans lines or reads is still found; each
/// line is then scrubbed again as text.
pub struct ScrubbedReader<R> {
    reader: BufReader<R>,
    scrubber: Arc<dyn TextScrubber>,
    buf: Vec<u8>,
    stream: Option<Box<dyn StreamScrubber>>,
    /// Scrubbed bytes not yet returned as a line (stream mode).
    pending: Vec<u8>,
    eof: bool,
}

impl<R: AsyncRead + Unpin> ScrubbedReader<R> {
    /// Wraps an async byte stream with buffered line-by-line scrubbing.
    pub fn new(inner: R, scrubber: Arc<dyn TextScrubber>) -> Self {
        let stream = scrubber.stream();
        Self {
            reader: BufReader::new(inner),
            scrubber,
            buf: Vec::new(),
            stream,
            pending: Vec::new(),
            eof: false,
        }
    }

    /// Reads the next chunk up to `\n` (or EOF) and returns it scrubbed, or `None` on EOF.
    ///
    /// Cancel safe: everything read is kept in `self` before the next await.
    pub async fn next_line_scrubbed(&mut self) -> Result<Option<String>, SandboxError> {
        if self.stream.is_some() {
            return self.next_line_streamed().await;
        }
        self.buf.clear();
        let bytes_read = self.reader.read_until(b'\n', &mut self.buf).await?;
        if bytes_read == 0 {
            return Ok(None);
        }
        let raw = String::from_utf8_lossy(&self.buf);
        Ok(Some(self.scrubber.scrub(&raw)))
    }

    async fn next_line_streamed(&mut self) -> Result<Option<String>, SandboxError> {
        loop {
            if let Some(pos) = self.pending.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = self.pending.drain(..=pos).collect();
                return Ok(Some(self.scrubber.scrub(&String::from_utf8_lossy(&line))));
            }
            if self.eof {
                if self.pending.is_empty() {
                    return Ok(None);
                }
                let rest = std::mem::take(&mut self.pending);
                return Ok(Some(self.scrubber.scrub(&String::from_utf8_lossy(&rest))));
            }
            let mut chunk = [0u8; 8192];
            let n = self.reader.read(&mut chunk).await?;
            let Some(stream) = self.stream.as_mut() else {
                return Ok(None);
            };
            if n == 0 {
                self.eof = true;
                self.pending.extend(stream.finish());
            } else {
                self.pending.extend(stream.push(&chunk[..n]));
            }
        }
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
///
/// When the child leads its own process group ([`SandboxedChild::from_group_leader`]),
/// [`SandboxedChild::kill`] and dropping the handle kill the whole group, so no descendant of
/// the child outlives it.
pub struct SandboxedChild {
    child: Child,
    stdout: Option<ScrubbedReader<ChildStdout>>,
    stderr: Option<ScrubbedReader<ChildStderr>>,
    /// Process group the child leads, killed on [`Self::kill`] and on drop.
    process_group: Option<u32>,
    /// Resources that must outlive the child (e.g. a per-run `nono` profile file).
    keep_alive: Vec<Box<dyn std::any::Any + Send + Sync>>,
}

impl SandboxedChild {
    /// Wraps a child spawned with [`crate::process_group::spawn_in_own_group`]. Killing or
    /// dropping the handle kills the child's whole process group.
    pub fn from_group_leader(child: Child, scrubber: Arc<dyn TextScrubber>) -> Self {
        let pgid = child.id();
        if let Some(pgid) = pgid {
            crate::process_group::register_group(pgid);
        }
        let mut sandboxed = Self::from_child(child, scrubber);
        sandboxed.process_group = pgid;
        sandboxed
    }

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
            process_group: None,
            keep_alive: Vec::new(),
        }
    }

    /// Process group the child leads, if it was spawned as a group leader.
    pub fn process_group(&self) -> Option<u32> {
        self.process_group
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

    /// Terminates the child process (and its process group) forcefully.
    pub async fn kill(&mut self) -> Result<(), SandboxError> {
        if let Some(pgid) = self.process_group {
            crate::process_group::kill_process_group(pgid);
        }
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

impl Drop for SandboxedChild {
    fn drop(&mut self) {
        // Like `kill_on_drop`, for the whole group: a dropped handle (a cancelled turn, an
        // aborted task) must not leave the agent or its descendants running unsupervised.
        if let Some(pgid) = self.process_group {
            crate::process_group::kill_process_group(pgid);
            crate::process_group::unregister_group(pgid);
        }
    }
}

/// Executes commands inside an OS-enforced or fallback isolation boundary.
pub trait SandboxRunner: Send + Sync {
    /// Human-readable backend identifier (e.g. `"nono"`, `"macos_seatbelt"`, `"direct_unsandboxed_test"`).
    fn name(&self) -> &'static str;

    /// What this backend can enforce beyond path grants. Callers use it to explain a refusal
    /// before a run; kernel backends also check it at spawn time and fail closed.
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities::BASIC
    }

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
        assert!(paths.contains(&PathBuf::from("/Users/tester/.bot-swarm/browsers")));

        let browser_paths = SandboxSpec::default_browser_denied_paths(
            Some(Path::new("/Users/tester")),
            Path::new("/Users/tester/.bot-swarm"),
        );
        assert!(browser_paths.contains(&PathBuf::from("/Users/tester/.ssh")));
        assert!(browser_paths.contains(&PathBuf::from("/Users/tester/.bot-swarm/vault")));
        assert!(browser_paths.contains(&PathBuf::from("/Users/tester/.bot-swarm/state.db")));
        assert!(browser_paths.contains(&PathBuf::from("/Users/tester/.bot-swarm/bots")));
        assert!(browser_paths.contains(&PathBuf::from(
            "/Users/tester/.bot-swarm/browsers/profiles"
        )));
        assert!(!browser_paths.contains(&PathBuf::from("/Users/tester/.bot-swarm/browsers")));
        assert!(!browser_paths.contains(&PathBuf::from(
            "/Users/tester/.bot-swarm/browsers/active"
        )));
        assert!(!browser_paths.contains(&PathBuf::from(
            "/Users/tester/.bot-swarm/browsers/runtimes"
        )));

        let spec = SandboxSpec::new("/tmp/workspace");
        let json = spec.to_json_pretty()?;
        assert!(json.contains("/tmp/workspace"));
        assert!(new_sandbox_run_id().starts_with("sbx_"));
        Ok(())
    }
}
