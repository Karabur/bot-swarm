//! Kernel-enforced sandbox runner supporting external `nono` CLI, built-in macOS Seatbelt,
//! and Linux Landlock (`nono` / `bwrap`) isolation (`T2.5`, `T8.1`).

use std::collections::{BTreeSet, HashMap};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::process::Command;

use crate::policy::{
    BackendCapabilities, BoxFuture, SandboxError, SandboxRunner, SandboxSpec, SandboxedChild,
    SandboxedOutput, TextScrubber,
};

/// Environment variable that selects the macOS sandbox backend explicitly (`seatbelt` or
/// `nono`). Unset: the platform default ([`KernelSandboxRunner::auto_detect`]).
pub const SANDBOX_BACKEND_ENV: &str = "BOT_SWARM_SANDBOX_BACKEND";

/// `AF_UNIX` socket of the macOS DNS resolver; needed for name lookups when the network is open.
const MACOS_MDNS_RESPONDER_SOCKET: &str = "/private/var/run/mDNSResponder";

/// Mach services every sandboxed child may look up. Everything else is closed: LaunchServices
/// (opening apps and URLs), TCC, distributed notifications, the Keychain, the clipboard, and
/// any service added in a later macOS release.
///
/// - `opendirectoryd`: user and group lookups (`getpwuid`, `id`, the home folder for `ssh`/`git`).
/// - `notification_center`: `notify(3)` (time zone and configuration changes).
/// - `logd`, `system.logger`: the process's own `os_log` and `syslog` messages.
/// - `bsd.dirhelper`: the per-user temp and cache folders (`confstr`).
/// - `cfprefsd`: CoreFoundation preferences; `cfprefsd` checks the client's sandbox before it
///   reads a preference file, so other apps' preferences stay closed.
/// - `FSEvents`: file watching (`node` watchers, test runners).
pub const MACOS_BASE_MACH_SERVICES: &[&str] = &[
    "com.apple.system.opendirectoryd.libinfo",
    "com.apple.system.opendirectoryd.membership",
    "com.apple.system.notification_center",
    "com.apple.logd",
    "com.apple.system.logger",
    "com.apple.bsd.dirhelper",
    "com.apple.cfprefsd.daemon",
    "com.apple.cfprefsd.agent",
    "com.apple.FSEvents",
];

/// Mach services a child with network access may also look up: DNS and proxy configuration,
/// and TLS certificate trust evaluation (Go programs such as `gh` verify certificates through
/// the system's trust service).
pub const MACOS_NETWORK_MACH_SERVICES: &[&str] = &[
    "com.apple.SystemConfiguration.configd",
    "com.apple.SystemConfiguration.DNSConfiguration",
    "com.apple.dnssd.service",
    "com.apple.networkd",
    "com.apple.trustd",
    "com.apple.trustd.agent",
    "com.apple.TrustEvaluationAgent",
    "com.apple.ocspd",
];

/// Mach services that give access to the user's clipboard.
const MACOS_CLIPBOARD_SERVICES: &[&str] = &["com.apple.pasteboard.1"];

/// Mach services that give access to the user's Keychain and security prompts.
const MACOS_KEYCHAIN_SERVICES: &[&str] = &[
    "com.apple.SecurityServer",
    "com.apple.securityd.xpc",
    "com.apple.security.agent",
];

/// Default location of the built-in macOS Seatbelt profile executor.
pub const MACOS_SANDBOX_EXEC_PATH: &str = "/usr/bin/sandbox-exec";

/// Target Linux Landlock ABI version (ABI v4 adds `LANDLOCK_ACCESS_NET_CONNECT_TCP`).
pub const LINUX_LANDLOCK_ABI_VERSION: u32 = 4;

/// Standard read-only system paths exposed inside Linux Landlock sandboxes.
pub const LINUX_SYSTEM_RO_PATHS: &[&str] = &[
    "/usr",
    "/lib",
    "/lib64",
    "/bin",
    "/etc/ssl",
    "/etc/resolv.conf",
];

/// Declarative per-session scratch pattern allowed read-write under Linux Landlock.
pub const LINUX_SESSION_TMP_PATTERN: &str = "/tmp/bs-sess-*";

/// Concrete wrapper executable used by [`KernelSandboxBackend::LinuxLandlock`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LinuxLandlockDriver {
    /// External `nono` CLI (`nono run ...`) applying Landlock LSM rules on Linux.
    NonoCli {
        /// Path to the `nono` executable.
        binary_path: PathBuf,
    },
    /// `bubblewrap` (`bwrap`) isolating mount/network namespaces alongside Landlock rules.
    Bubblewrap {
        /// Path to the `bwrap` executable.
        binary_path: PathBuf,
    },
}

/// Declarative Linux Landlock ruleset specification derived from a [`SandboxSpec`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandlockRulesetSpec {
    /// Target Landlock ABI version (v4+ enforces `net_tcp_connect`).
    pub abi_version: u32,
    /// Canonicalized read-only paths (system paths + allowed readable paths).
    pub read_only_paths: Vec<PathBuf>,
    /// Canonicalized read-write paths (`spec.writable_paths` + `/tmp/bs-sess-*`).
    pub read_write_paths: Vec<PathBuf>,
    /// Canonicalized denied paths verified never to overlap `read_only_paths` or `read_write_paths`.
    pub denied_paths: Vec<PathBuf>,
    /// Whether network access is permitted.
    pub allow_network: bool,
    /// Whether outbound TCP connect (`net_tcp_connect`) is restricted (`!allow_network`).
    pub enforce_net_tcp_connect: bool,
    /// Canonicalized [`SandboxSpec::write_denied_paths`] that overlap a read-write path. `bwrap`
    /// mounts each one read-only over the writable bind.
    #[serde(default)]
    pub write_denied_paths: Vec<PathBuf>,
    /// Canonicalized [`SandboxSpec::unix_socket_connect`] sockets. `bwrap` binds each socket
    /// file alone, so its neighbours (another broker's socket) stay outside the mount namespace.
    #[serde(default)]
    pub unix_sockets: Vec<PathBuf>,
}

/// Alias for [`LandlockRulesetSpec`] representing a validated Linux Landlock sandbox profile.
pub type LinuxLandlockProfile = LandlockRulesetSpec;

/// Kernel sandbox execution backend used by [`KernelSandboxRunner`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum KernelSandboxBackend {
    /// Wrap invocations with the external `nono` CLI (`nono run ...`).
    NonoCli {
        /// Path to the `nono` executable.
        binary_path: PathBuf,
    },
    /// Enforce isolation directly via macOS Seatbelt (`/usr/bin/sandbox-exec -p <sbpl>`).
    #[cfg(target_os = "macos")]
    MacOsSeatbelt {
        /// Path to `sandbox-exec` (normally `/usr/bin/sandbox-exec`).
        sandbox_exec_path: PathBuf,
    },
    /// Enforce isolation on Linux via Landlock LSM (`nono` CLI or `bwrap` wrapper).
    LinuxLandlock {
        /// Concrete Linux wrapper driver (`nono` or `bwrap`).
        driver: LinuxLandlockDriver,
    },
}

/// Concrete command-line invocation constructed for a [`SandboxSpec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxInvocation {
    /// Outer wrapper binary to execute (`nono`, `sandbox-exec`, or `bwrap`).
    pub executable: PathBuf,
    /// Arguments passed directly to `executable` (never routed through `sh -c`).
    pub args: Vec<String>,
    /// Working directory for the spawned process.
    pub cwd: PathBuf,
    /// Environment variables applied to the spawned process.
    pub env: HashMap<String, String>,
    /// Inherited environment variables removed from the spawned process.
    pub env_remove: Vec<String>,
    /// Generated macOS Seatbelt SBPL profile when using [`KernelSandboxBackend::MacOsSeatbelt`].
    pub generated_sbpl: Option<String>,
    /// Generated Linux Landlock ruleset spec when using [`KernelSandboxBackend::LinuxLandlock`].
    pub generated_landlock: Option<LandlockRulesetSpec>,
    /// Per-run `nono` profile (written to disk at spawn time and passed via `--profile`).
    pub nono_profile: Option<NonoRunProfile>,
}

/// Per-run `nono` profile carrying the [`SandboxSpec::denied_paths`] deny list.
///
/// `nono` CLI flags can only *grant* access, so a denied path inside a granted directory (for
/// example a `.ssh` folder inside a task worktree) would stay readable. A profile's
/// `filesystem.deny` list closes that gap: on macOS nono emits Seatbelt deny rules that win over
/// every grant; on Linux nono refuses to start when a deny overlaps a grant (fail closed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NonoRunProfile {
    /// Where [`KernelSandboxRunner`] writes the profile (mode `0600`) before spawning `nono`.
    pub path: PathBuf,
    /// Profile JSON: `extends: "default"` plus `filesystem.deny`.
    pub json: serde_json::Value,
}

/// What `bwrap` enforces. The child sees only the paths that are bound into its mount
/// namespace, so a path socket (the Docker socket, the user's ssh-agent, another broker's
/// socket) that is not listed does not exist for it, and D-Bus or Wayland sockets (secret
/// service, clipboard) are not reachable. Write-denied paths are bound read-only over the
/// writable binds. Not covered: the loopback-only network of proxy mode (that needs a private
/// network namespace, which also hides the gateway), and abstract Unix sockets while the network
/// namespace is shared.
pub const LINUX_BWRAP_CAPABILITIES: BackendCapabilities = BackendCapabilities {
    filters_unix_sockets: true,
    filters_host_services: true,
    write_denies_inside_grants: true,
    limits_network_to_loopback: false,
    blocks_network: true,
    enforces_deny_list: true,
};

/// Name of the base `nono` profile every generated run profile extends.
///
/// `nono run` without `--profile` resolves the same `default` groups, so extending it keeps
/// nono's built-in protections (credential, keychain, browser data, shell history denials).
pub const NONO_BASE_PROFILE: &str = "default";

/// OS-kernel sandbox runner implementing [`SandboxRunner`].
///
/// Supports:
/// 1. External `nono` CLI wrapper (`nono run ...`) when `nono` is installed on `PATH`.
/// 2. Built-in macOS Seatbelt enforcement (`/usr/bin/sandbox-exec -p <sbpl>`) with zero
///    external binary dependencies (`NFR-U3`).
/// 3. Linux Landlock LSM isolation via `nono` or `bwrap` (`T8.1`).
#[derive(Debug, Clone)]
pub struct KernelSandboxRunner {
    backend: KernelSandboxBackend,
    /// Private directory for per-run `nono` profiles (always denied inside the sandbox).
    nono_profile_dir: PathBuf,
    /// Refuse a spec that the backend cannot enforce in full ([`BackendCapabilities::gaps`]).
    enforce_capabilities: bool,
}

/// Default directory for per-run `nono` profiles when the caller does not set one.
pub fn default_nono_profile_dir() -> PathBuf {
    std::env::temp_dir().join("bot-swarm-nono-profiles")
}

impl KernelSandboxRunner {
    /// Creates a runner backed by an explicit [`KernelSandboxBackend`].
    ///
    /// The runner refuses a spec that the backend cannot enforce in full, on every platform.
    pub fn with_backend(backend: KernelSandboxBackend) -> Self {
        Self {
            backend,
            nono_profile_dir: default_nono_profile_dir(),
            enforce_capabilities: true,
        }
    }

    /// Sets whether a spec with rules this backend cannot enforce is refused (`true`, the
    /// default) or run with a logged warning (`false`, for tests of one rule only).
    pub fn with_capability_enforcement(mut self, enforce: bool) -> Self {
        self.enforce_capabilities = enforce;
        self
    }

    /// Stores per-run `nono` profiles in `dir` (created `0700` on first spawn).
    ///
    /// Use a directory that no sandboxed agent can write, e.g. under `~/.bot-swarm`. The
    /// directory is also added to every run's deny list.
    pub fn with_nono_profile_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.nono_profile_dir = dir.into();
        self
    }

    /// Directory that holds per-run `nono` profiles.
    pub fn nono_profile_dir(&self) -> &Path {
        &self.nono_profile_dir
    }

    /// Creates a runner wrapping an external `nono` binary path.
    pub fn nono_cli(binary_path: impl Into<PathBuf>) -> Self {
        Self::with_backend(KernelSandboxBackend::NonoCli {
            binary_path: binary_path.into(),
        })
    }

    /// Creates a Linux Landlock runner with an explicit [`LinuxLandlockDriver`].
    pub fn linux_landlock(driver: LinuxLandlockDriver) -> Self {
        Self::with_backend(KernelSandboxBackend::LinuxLandlock { driver })
    }

    /// Creates a Linux Landlock runner backed by `nono` CLI.
    pub fn linux_nono(binary_path: impl Into<PathBuf>) -> Self {
        Self::linux_landlock(LinuxLandlockDriver::NonoCli {
            binary_path: binary_path.into(),
        })
    }

    /// Creates a Linux Landlock runner backed by `bubblewrap` (`bwrap`).
    pub fn linux_bwrap(binary_path: impl Into<PathBuf>) -> Self {
        Self::linux_landlock(LinuxLandlockDriver::Bubblewrap {
            binary_path: binary_path.into(),
        })
    }

    /// Creates a runner using built-in `/usr/bin/sandbox-exec` Seatbelt enforcement on macOS.
    #[cfg(target_os = "macos")]
    pub fn macos_seatbelt() -> Result<Self, SandboxError> {
        Self::macos_seatbelt_with_binary(PathBuf::from(MACOS_SANDBOX_EXEC_PATH))
    }

    /// Creates a macOS Seatbelt runner with a custom `sandbox-exec` binary path.
    #[cfg(target_os = "macos")]
    pub fn macos_seatbelt_with_binary(sandbox_exec_path: PathBuf) -> Result<Self, SandboxError> {
        if !sandbox_exec_path.exists() {
            return Err(SandboxError::BinaryNotFound(
                sandbox_exec_path.display().to_string(),
            ));
        }
        Ok(Self::with_backend(KernelSandboxBackend::MacOsSeatbelt {
            sandbox_exec_path,
        }))
    }

    /// Auto-detects the best available kernel sandbox backend on the host.
    ///
    /// - On Linux (`#[cfg(target_os = "linux")]`): prefers `bwrap` on `PATH`, then `nono` on
    ///   `PATH`, with [`KernelSandboxBackend::LinuxLandlock`]. `bwrap` comes first because it
    ///   enforces write-denied paths and Unix socket limits; Landlock through `nono` cannot, so
    ///   every turn on it is refused.
    /// - On macOS: the built-in `/usr/bin/sandbox-exec` Seatbelt backend. `nono` is used only
    ///   when [`SANDBOX_BACKEND_ENV`] is set to `nono`.
    pub fn auto_detect() -> Result<Self, SandboxError> {
        let choice = std::env::var(SANDBOX_BACKEND_ENV).ok();
        Self::auto_detect_for(choice.as_deref())
    }

    /// [`Self::auto_detect`] with the value of [`SANDBOX_BACKEND_ENV`] passed in.
    pub(crate) fn auto_detect_for(choice: Option<&str>) -> Result<Self, SandboxError> {
        let choice = normalize_backend_choice(choice);

        #[cfg(target_os = "linux")]
        {
            let _ = choice;
            if let Some(bwrap_path) = find_binary_in_path("bwrap") {
                return Ok(Self::linux_bwrap(bwrap_path));
            }
            if let Some(nono_path) = find_binary_in_path("nono") {
                return Ok(Self::linux_nono(nono_path));
            }
            Err(SandboxError::UnsupportedPlatform(
                "neither `nono` nor `bwrap` was found on PATH for LinuxLandlock".to_owned(),
            ))
        }

        #[cfg(not(target_os = "linux"))]
        {
            // The backend is an explicit choice, never a side effect of `PATH`: the built-in
            // Seatbelt generator is the macOS default; `nono` runs only when asked for.
            match choice.as_deref() {
                Some("nono") => {
                    return find_binary_in_path("nono")
                        .map(Self::nono_cli)
                        .ok_or_else(|| {
                            SandboxError::BinaryNotFound(format!(
                                "`nono` (requested by {SANDBOX_BACKEND_ENV}) was not found on PATH"
                            ))
                        });
                }
                Some("seatbelt") | None => {}
                Some(other) => {
                    return Err(SandboxError::UnsupportedPlatform(format!(
                        "unknown sandbox backend `{other}` in {SANDBOX_BACKEND_ENV} \
                         (expected `seatbelt` or `nono`)"
                    )));
                }
            }

            #[cfg(target_os = "macos")]
            {
                let seatbelt = PathBuf::from(MACOS_SANDBOX_EXEC_PATH);
                if seatbelt.exists() {
                    return Ok(Self::with_backend(KernelSandboxBackend::MacOsSeatbelt {
                        sandbox_exec_path: seatbelt,
                    }));
                }
            }

            Err(SandboxError::UnsupportedPlatform(
                "`/usr/bin/sandbox-exec` was not found".to_owned(),
            ))
        }
    }

    /// Returns the configured backend.
    pub fn backend(&self) -> &KernelSandboxBackend {
        &self.backend
    }

    /// Builds the exact outer process invocation without spawning it.
    pub fn build_invocation(
        &self,
        spec: &SandboxSpec,
        program: &Path,
        args: &[String],
    ) -> Result<SandboxInvocation, SandboxError> {
        validate_spec_and_program(spec, program)?;
        let canonical_cwd = canonicalize_best_effort(&spec.cwd);

        match &self.backend {
            KernelSandboxBackend::NonoCli { binary_path } => {
                let profile = self.nono_run_profile(spec)?;
                let nono_args =
                    build_nono_cli_args(spec, &canonical_cwd, program, args, Some(&profile.path))?;
                Ok(SandboxInvocation {
                    executable: binary_path.clone(),
                    args: nono_args,
                    cwd: canonical_cwd,
                    env: spec.env.clone(),
                    env_remove: spec.env_remove.clone(),
                    generated_sbpl: None,
                    generated_landlock: None,
                    nono_profile: Some(profile),
                })
            }
            #[cfg(target_os = "macos")]
            KernelSandboxBackend::MacOsSeatbelt { sandbox_exec_path } => {
                let sbpl = generate_seatbelt_profile(spec)?;
                let mut exec_args = Vec::with_capacity(4 + args.len());
                exec_args.push("-p".to_owned());
                exec_args.push(sbpl.clone());
                exec_args.push(program.to_string_lossy().into_owned());
                exec_args.extend(args.iter().cloned());

                Ok(SandboxInvocation {
                    executable: sandbox_exec_path.clone(),
                    args: exec_args,
                    cwd: canonical_cwd,
                    env: spec.env.clone(),
                    env_remove: spec.env_remove.clone(),
                    generated_sbpl: Some(sbpl),
                    generated_landlock: None,
                    nono_profile: None,
                })
            }
            KernelSandboxBackend::LinuxLandlock { driver } => {
                let ruleset = generate_landlock_ruleset_spec(spec)?;
                let (executable, exec_args, nono_profile) = match driver {
                    LinuxLandlockDriver::NonoCli { binary_path } => {
                        let profile = self.nono_run_profile(spec)?;
                        let nono_args = build_nono_cli_args(
                            spec,
                            &canonical_cwd,
                            program,
                            args,
                            Some(&profile.path),
                        )?;
                        (binary_path.clone(), nono_args, Some(profile))
                    }
                    LinuxLandlockDriver::Bubblewrap { binary_path } => (
                        binary_path.clone(),
                        build_bwrap_args(&ruleset, &canonical_cwd, program, args),
                        None,
                    ),
                };

                Ok(SandboxInvocation {
                    executable,
                    args: exec_args,
                    cwd: canonical_cwd,
                    env: spec.env.clone(),
                    env_remove: spec.env_remove.clone(),
                    generated_sbpl: None,
                    generated_landlock: Some(ruleset),
                    nono_profile,
                })
            }
        }
    }

    /// Builds the per-run `nono` profile for `spec` at a fresh path in the profile directory.
    fn nono_run_profile(&self, spec: &SandboxSpec) -> Result<NonoRunProfile, SandboxError> {
        let profile_dir = canonicalize_best_effort(&self.nono_profile_dir);
        let json = build_nono_profile(spec, std::slice::from_ref(&profile_dir))?;
        let name = format!("run-{}.json", ulid::Ulid::new().to_string().to_lowercase());
        Ok(NonoRunProfile {
            path: profile_dir.join(name),
            json,
        })
    }
}

/// Deletes a written per-run `nono` profile when the sandboxed child is dropped.
#[derive(Debug)]
struct NonoProfileFile(PathBuf);

impl Drop for NonoProfileFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Writes `profile` with mode `0600` (`O_EXCL`) inside a `0700` directory owned by this user.
async fn write_nono_profile(profile: &NonoRunProfile) -> Result<NonoProfileFile, SandboxError> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use tokio::io::AsyncWriteExt;

    let dir = profile.path.parent().ok_or_else(|| {
        SandboxError::InvalidSpec(format!(
            "nono profile path `{}` has no parent directory",
            profile.path.display()
        ))
    })?;
    tokio::fs::create_dir_all(dir).await?;
    let bytes = serde_json::to_vec_pretty(&profile.json)
        .map_err(|e| SandboxError::InvalidSpec(format!("cannot encode nono profile: {e}")))?;
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&profile.path)
        .await?;
    let guard = NonoProfileFile(profile.path.clone());

    // The directory must belong to us: another user who owns it could swap the profile.
    let dir_meta = tokio::fs::metadata(dir).await?;
    let file_meta = file.metadata().await?;
    if dir_meta.uid() != file_meta.uid() {
        return Err(SandboxError::InvalidSpec(format!(
            "nono profile directory `{}` is owned by another user",
            dir.display()
        )));
    }
    if dir_meta.permissions().mode() & 0o077 != 0 {
        tokio::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).await?;
    }
    file.write_all(&bytes).await?;
    file.flush().await?;
    Ok(guard)
}

impl SandboxRunner for KernelSandboxRunner {
    fn name(&self) -> &'static str {
        match &self.backend {
            KernelSandboxBackend::NonoCli { .. } => "nono",
            #[cfg(target_os = "macos")]
            KernelSandboxBackend::MacOsSeatbelt { .. } => "macos_seatbelt",
            KernelSandboxBackend::LinuxLandlock { .. } => "linux_landlock",
        }
    }

    fn capabilities(&self) -> BackendCapabilities {
        match &self.backend {
            #[cfg(target_os = "macos")]
            KernelSandboxBackend::MacOsSeatbelt { .. } => BackendCapabilities::FULL,
            KernelSandboxBackend::LinuxLandlock {
                driver: LinuxLandlockDriver::Bubblewrap { .. },
            } => LINUX_BWRAP_CAPABILITIES,
            // `nono run` flags and the per-run profile carry grants and the deny list only.
            // Landlock cannot make a path read-only inside a writable grant, and it does not
            // govern `connect()` on a Unix socket.
            KernelSandboxBackend::NonoCli { .. }
            | KernelSandboxBackend::LinuxLandlock {
                driver: LinuxLandlockDriver::NonoCli { .. },
            } => BackendCapabilities::BASIC,
        }
    }

    fn spawn<'a>(
        &'a self,
        spec: &'a SandboxSpec,
        program: &'a Path,
        args: &'a [String],
        scrubber: Arc<dyn TextScrubber>,
    ) -> BoxFuture<'a, Result<SandboxedChild, SandboxError>> {
        Box::pin(async move {
            let mut gaps = self.capabilities().gaps(spec);
            if !gaps.is_empty() {
                if self.enforce_capabilities {
                    if matches!(
                        self.backend,
                        KernelSandboxBackend::LinuxLandlock {
                            driver: LinuxLandlockDriver::NonoCli { .. }
                        }
                    ) {
                        gaps.push(
                            "install bubblewrap (`bwrap`), which enforces these rules on Linux"
                                .to_owned(),
                        );
                    }
                    return Err(SandboxError::UnsupportedByBackend {
                        backend: self.name(),
                        gaps,
                    });
                }
                tracing::warn!(
                    backend = self.name(),
                    gaps = %gaps.join("; "),
                    "sandbox backend cannot enforce part of the policy; running with the gap"
                );
            }
            let invocation = self.build_invocation(spec, program, args)?;
            let profile_guard = match &invocation.nono_profile {
                Some(profile) => Some(write_nono_profile(profile).await?),
                None => None,
            };
            let mut cmd = Command::new(&invocation.executable);
            if spec.clear_env {
                cmd.env_clear();
            }
            for key in &invocation.env_remove {
                cmd.env_remove(key);
            }
            cmd.args(&invocation.args)
                .current_dir(&invocation.cwd)
                .envs(&invocation.env)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());

            #[cfg(target_os = "linux")]
            if let Some(ref ruleset) = invocation.generated_landlock {
                tracing::debug!(
                    backend = self.name(),
                    abi_version = ruleset.abi_version,
                    enforce_net_tcp_connect = ruleset.enforce_net_tcp_connect,
                    ro_count = ruleset.read_only_paths.len(),
                    rw_count = ruleset.read_write_paths.len(),
                    "applying LinuxLandlock invocation"
                );
            }

            tracing::debug!(
                backend = self.name(),
                executable = %invocation.executable.display(),
                cwd = %invocation.cwd.display(),
                "spawning kernel-sandboxed child process"
            );

            crate::process_group::spawn_in_own_group(&mut cmd);
            let child = cmd.spawn().map_err(|source| SandboxError::SpawnFailed {
                program: invocation.executable.display().to_string(),
                source,
            })?;

            let mut sandboxed = SandboxedChild::from_group_leader(child, scrubber);
            if let Some(guard) = profile_guard {
                sandboxed.keep_alive(Box::new(guard));
            }
            Ok(sandboxed)
        })
    }
}

/// Returns `true` when `sandbox-exec` failed because macOS forbids nested `sandbox_init`.
pub fn is_nested_seatbelt_eperm(output: &SandboxedOutput) -> bool {
    if output.exit_code == Some(0) {
        return false;
    }
    output
        .stderr
        .contains("sandbox_apply: Operation not permitted")
        || (output.stderr.contains("sandbox_init")
            && output.stderr.contains("Operation not permitted"))
}

/// Generates a macOS Seatbelt SBPL profile enforcing [`SandboxSpec`].
///
/// - Default-denies all operations (`(deny default)`).
/// - Grants read-only access to standard macOS system toolchains and libraries plus
///   `spec.readable_paths` and `spec.cwd`.
/// - Restricts `file-write*` strictly to canonicalized `spec.writable_paths`
///   and `/dev/null` (plus standard tty/pty/zero devices needed by shells).
/// - Denies `file-read*`, `file-read-metadata`, and `file-write*` on canonicalized
///   `spec.denied_paths` **after** all allow rules so denials always win.
/// - Toggles `(allow network*)` vs `(deny network*)` from `spec.allow_network`.
pub fn generate_seatbelt_profile(spec: &SandboxSpec) -> Result<String, SandboxError> {
    if spec.cwd.as_os_str().is_empty() {
        return Err(SandboxError::InvalidSpec(
            "SandboxSpec.cwd cannot be empty".to_owned(),
        ));
    }

    let canonical_denied: Vec<PathBuf> = spec
        .denied_paths
        .iter()
        .map(|p| resolve_against_cwd(&spec.cwd, p))
        .collect();

    let canonical_writable: Vec<PathBuf> = spec
        .writable_paths
        .iter()
        .map(|p| resolve_against_cwd(&spec.cwd, p))
        .collect();

    for w in &canonical_writable {
        if let Some(d) = canonical_denied
            .iter()
            .find(|d| w == *d || w.starts_with(d))
        {
            return Err(SandboxError::InvalidSpec(format!(
                "writable path `{}` is inside denied path `{}`",
                w.display(),
                d.display()
            )));
        }
    }

    let mut lines = vec![
        "(version 1)".to_owned(),
        "(deny default)".to_owned(),
        String::new(),
        ";; Process execution, fork, IPC, sysctl, and path stat metadata".to_owned(),
        "(allow process-exec)".to_owned(),
        "(allow process-fork)".to_owned(),
        "(allow signal (target same-sandbox))".to_owned(),
        "(allow process-info* (target same-sandbox))".to_owned(),
        "(allow sysctl-read)".to_owned(),
        "(allow ipc-posix-shm*)".to_owned(),
        "(allow file-read-metadata)".to_owned(),
    ];
    // Mach services: an allowlist. Host services open only when the spec turns them on.
    let mut allowed_services: Vec<&str> = MACOS_BASE_MACH_SERVICES.to_vec();
    if spec.allow_network {
        allowed_services.extend(MACOS_NETWORK_MACH_SERVICES);
    }
    let mut denied_services: Vec<&str> = Vec::new();
    if spec.host_services.clipboard {
        allowed_services.extend(MACOS_CLIPBOARD_SERVICES);
    } else {
        denied_services.extend(MACOS_CLIPBOARD_SERVICES);
    }
    if spec.host_services.keychain {
        allowed_services.extend(MACOS_KEYCHAIN_SERVICES);
    } else {
        denied_services.extend(MACOS_KEYCHAIN_SERVICES);
    }
    lines.push(format!(
        "(allow mach-lookup {})",
        allowed_services
            .iter()
            .map(|name| format!("(global-name \"{name}\")"))
            .collect::<Vec<_>>()
            .join(" ")
    ));
    // The closed host services are also denied by name (last matching rule wins), so a later
    // change to the allowlist cannot open them by accident.
    if !denied_services.is_empty() {
        let names = denied_services
            .iter()
            .map(|name| format!("(global-name \"{name}\")"))
            .collect::<Vec<_>>()
            .join(" ");
        lines.push(format!("(deny mach-lookup {names})"));
    }
    lines.push(String::new());
    lines
        .push(";; System runtime, shared libraries, and toolchain binaries (read-only)".to_owned());
    let system_ro_subpaths = [
        "/System",
        "/usr/lib",
        "/usr/share",
        "/usr/bin",
        "/usr/sbin",
        "/bin",
        "/sbin",
        "/Library/Apple",
        "/opt/homebrew",
        "/usr/local",
        "/private/var/db/dyld",
        "/private/var/db/timezone",
        "/private/etc",
        "/private/var/run",
    ];
    for sys_path in system_ro_subpaths {
        let escaped = escape_sbpl_string(sys_path)?;
        lines.push(format!("(allow file-read* (subpath \"{escaped}\"))"));
    }

    // dyld lists the root directory (`file-read-data` on `/` itself, not its children)
    // while it locates the shared cache. Without this, every process aborts inside dyld
    // (`ignition_halt` <- `dyld4::CacheFinder`) before `main` on macOS 27. `literal`
    // grants only the directory listing of `/`; it does not reach any subpath.
    lines.push("(allow file-read-data (literal \"/\"))".to_owned());
    lines.push("(allow file-read* (literal \"/dev/null\") (literal \"/dev/zero\") (literal \"/dev/random\") (literal \"/dev/urandom\") (literal \"/dev/tty\") (literal \"/dev/dtracehelper\") (regex #\"^/dev/fd/\"))".to_owned());
    lines.push(String::new());

    // IP traffic and Unix sockets are separate grants: `(allow network*)` would also open
    // every `AF_UNIX` socket on the machine (Docker, the user's ssh-agent), which file rules
    // cannot close because `connect()` is not a file operation.
    lines.push(";; Network policy".to_owned());
    if spec.allow_network && spec.local_network_only {
        // Proxy mode: the listed loopback ports only (the session gateway, granted local
        // services). The child reaches other hosts through the gateway. No name lookups: the
        // proxy resolves names, so a name cannot carry data out. Other loopback ports (the
        // user's databases, dev servers, local model servers) stay closed.
        lines.push("(deny network*)".to_owned());
        let ports: BTreeSet<u16> = spec.loopback_ports.iter().copied().collect();
        for port in ports {
            lines.push(format!(
                "(allow network-outbound (remote ip \"localhost:{port}\"))"
            ));
        }
    } else if spec.allow_network {
        lines.push("(allow network-outbound (remote ip \"*:*\"))".to_owned());
        lines.push("(allow network-inbound (local ip \"*:*\"))".to_owned());
        lines.push("(allow network-bind (local ip \"*:*\"))".to_owned());
        lines.push(format!(
            "(allow network-outbound (remote unix-socket (path-literal \"{MACOS_MDNS_RESPONDER_SOCKET}\")))"
        ));
    } else {
        lines.push("(deny network*)".to_owned());
    }
    let mut socket_set = BTreeSet::new();
    for p in &spec.unix_socket_connect {
        socket_set.insert(resolve_against_cwd(&spec.cwd, p));
    }
    for p in &socket_set {
        let escaped = escape_sbpl_path(p)?;
        lines.push(format!(
            "(allow network-outbound (remote unix-socket (path-literal \"{escaped}\")))"
        ));
    }
    let mut socket_dir_set = BTreeSet::new();
    for p in &spec.unix_socket_dirs {
        socket_dir_set.insert(resolve_against_cwd(&spec.cwd, p));
    }
    for p in &socket_dir_set {
        let escaped = escape_sbpl_path(p)?;
        lines.push(format!(
            "(allow network-bind network-inbound (local unix-socket (subpath \"{escaped}\")))"
        ));
        lines.push(format!(
            "(allow network-outbound (remote unix-socket (subpath \"{escaped}\")))"
        ));
    }
    lines.push(String::new());

    lines.push(";; Explicitly allowed readable paths and cwd".to_owned());
    let mut readable_set = BTreeSet::new();
    let canonical_cwd = canonicalize_best_effort(&spec.cwd);
    if !is_path_denied(&canonical_cwd, &canonical_denied) {
        readable_set.insert(canonical_cwd);
    }
    for p in &spec.readable_paths {
        let resolved = resolve_against_cwd(&spec.cwd, p);
        if !is_path_denied(&resolved, &canonical_denied) {
            readable_set.insert(resolved);
        }
    }
    for p in &readable_set {
        let escaped = escape_sbpl_path(p)?;
        lines.push(format!("(allow file-read* (subpath \"{escaped}\"))"));
    }
    lines.push(String::new());

    // No blanket grant for `/private/tmp`: it is shared by every program of the user, so one
    // agent could read another agent's temp files. Callers grant a private temp directory and
    // point `TMPDIR` at it.
    lines.push(";; Restricted writable paths (+ /dev/null)".to_owned());
    lines.push("(allow file-write* (literal \"/dev/null\"))".to_owned());
    let mut writable_set = BTreeSet::new();
    for p in canonical_writable {
        writable_set.insert(p);
    }
    for p in &writable_set {
        let escaped = escape_sbpl_path(p)?;
        lines.push(format!(
            "(allow file-read* file-write* (subpath \"{escaped}\"))"
        ));
    }
    lines.push(String::new());

    lines.push(
        ";; Explicit denials (placed last so they override broader readable/cwd grants)".to_owned(),
    );
    let mut denied_set = BTreeSet::new();
    for p in canonical_denied {
        denied_set.insert(p);
    }
    for p in &denied_set {
        let escaped = escape_sbpl_path(p)?;
        lines.push(format!(
            "(deny file-read* file-read-metadata file-write* (subpath \"{escaped}\"))"
        ));
    }
    let mut write_denied_set = BTreeSet::new();
    for p in &spec.write_denied_paths {
        write_denied_set.insert(resolve_against_cwd(&spec.cwd, p));
    }
    for p in &write_denied_set {
        let escaped = escape_sbpl_path(p)?;
        lines.push(format!("(deny file-write* (subpath \"{escaped}\"))"));
    }

    Ok(lines.join("\n"))
}

/// Builds the per-run `nono` profile JSON that enforces `spec.denied_paths`.
///
/// The profile extends [`NONO_BASE_PROFILE`] and lists every canonicalized denied path (plus
/// `extra_denied`) under `filesystem.deny`. Grants stay on the command line
/// ([`build_nono_cli_args`]); nono applies the deny list on top of them, so a denied path inside a
/// granted directory stays unreadable and unwritable.
pub fn build_nono_profile(
    spec: &SandboxSpec,
    extra_denied: &[PathBuf],
) -> Result<serde_json::Value, SandboxError> {
    let mut denied = BTreeSet::new();
    for p in spec.denied_paths.iter().chain(extra_denied) {
        validate_path_no_nul(p)?;
        let resolved = resolve_against_cwd(&spec.cwd, p);
        let text = resolved.to_str().ok_or_else(|| {
            SandboxError::InvalidSpec(format!("non-UTF-8 denied path: {}", resolved.display()))
        })?;
        denied.insert(text.to_owned());
    }
    Ok(serde_json::json!({
        "meta": {
            "name": "bot-swarm-run",
            "description": "Generated by Bot Swarm for one sandboxed run: nono default base plus the Bot Swarm deny list",
        },
        "extends": NONO_BASE_PROFILE,
        "filesystem": {
            "deny": denied.into_iter().collect::<Vec<_>>(),
        },
    }))
}

/// Constructs explicit `nono run ...` CLI arguments for a [`SandboxSpec`].
///
/// `profile_path` is the per-run profile from [`build_nono_profile`] (`--profile`); it carries the
/// deny list, which nono has no CLI flag for. Pass `None` only for diagnostics: without it,
/// `spec.denied_paths` inside granted paths are **not** enforced.
pub fn build_nono_cli_args(
    spec: &SandboxSpec,
    canonical_cwd: &Path,
    program: &Path,
    args: &[String],
    profile_path: Option<&Path>,
) -> Result<Vec<String>, SandboxError> {
    let canonical_denied: Vec<PathBuf> = spec
        .denied_paths
        .iter()
        .map(|p| resolve_against_cwd(&spec.cwd, p))
        .collect();

    let mut nono_args = vec![
        "run".to_owned(),
        "--silent".to_owned(),
        "--no-diagnostics".to_owned(),
        "--no-audit".to_owned(),
        "--no-rollback".to_owned(),
    ];
    if let Some(profile) = profile_path {
        nono_args.push("--profile".to_owned());
        nono_args.push(profile.to_string_lossy().into_owned());
    }
    nono_args.extend([
        "--allow-cwd".to_owned(),
        "--workdir".to_owned(),
        canonical_cwd.to_string_lossy().into_owned(),
    ]);

    if !spec.allow_network {
        nono_args.push("--block-net".to_owned());
    }

    for p in &spec.readable_paths {
        let resolved = resolve_against_cwd(&spec.cwd, p);
        if is_path_denied(&resolved, &canonical_denied) {
            continue;
        }
        // Landlock cannot carve a deny out of a grant, and nono refuses to start when a deny
        // overlaps a grant. Drop read-only grants that contain a denied path (same rule as
        // `generate_landlock_ruleset_spec`) so one broad read grant does not block every run.
        if cfg!(target_os = "linux") && canonical_denied.iter().any(|d| d.starts_with(&resolved)) {
            tracing::warn!(
                path = %resolved.display(),
                "dropping read-only grant that contains a denied path (Landlock cannot deny inside it)"
            );
            continue;
        }
        let flag = if resolved.is_file() {
            "--read-file"
        } else {
            "--read"
        };
        nono_args.push(flag.to_owned());
        nono_args.push(resolved.to_string_lossy().into_owned());
    }

    for p in &spec.writable_paths {
        let resolved = resolve_against_cwd(&spec.cwd, p);
        if let Some(d) = canonical_denied
            .iter()
            .find(|d| resolved == **d || resolved.starts_with(d))
        {
            return Err(SandboxError::InvalidSpec(format!(
                "writable path `{}` is inside denied path `{}`",
                resolved.display(),
                d.display()
            )));
        }
        let flag = if resolved.is_file() {
            "--allow-file"
        } else {
            "--allow"
        };
        nono_args.push(flag.to_owned());
        nono_args.push(resolved.to_string_lossy().into_owned());
    }

    for p in &spec.unix_socket_connect {
        let resolved = resolve_against_cwd(&spec.cwd, p);
        nono_args.push("--allow-unix-socket".to_owned());
        nono_args.push(resolved.to_string_lossy().into_owned());
    }
    for p in &spec.unix_socket_dirs {
        let resolved = resolve_against_cwd(&spec.cwd, p);
        nono_args.push("--allow-unix-socket-subtree-bind".to_owned());
        nono_args.push(resolved.to_string_lossy().into_owned());
    }

    nono_args.push("--".to_owned());
    nono_args.push(program.to_string_lossy().into_owned());
    nono_args.extend(args.iter().cloned());

    Ok(nono_args)
}

/// Generates and validates a Linux [`LandlockRulesetSpec`] from a [`SandboxSpec`] (`T8.1`).
///
/// - Canonicalizes all paths via [`canonicalize_best_effort`].
/// - Separates read-only system paths (`/usr`, `/lib`, `/lib64`, `/bin`, `/etc/ssl`,
///   `/etc/resolv.conf`) plus non-denied `cwd`/`readable_paths` from read-write
///   `spec.writable_paths` + `/tmp/bs-sess-*`.
/// - Rejects any writable path overlapping `spec.denied_paths` (including ancestors/descendants
///   such as `~/.ssh`, `~/.aws`, `~/.gnupg`, `~/.bot-swarm/packages`, `~/.bot-swarm/vault`)
///   since Landlock rules are strictly additive.
/// - Enables `enforce_net_tcp_connect` (`LANDLOCK_ACCESS_NET_CONNECT_TCP`) when `!spec.allow_network`.
pub fn generate_landlock_ruleset_spec(
    spec: &SandboxSpec,
) -> Result<LandlockRulesetSpec, SandboxError> {
    if spec.cwd.as_os_str().is_empty() {
        return Err(SandboxError::InvalidSpec(
            "SandboxSpec.cwd cannot be empty".to_owned(),
        ));
    }
    validate_path_no_nul(&spec.cwd)?;
    for p in spec
        .readable_paths
        .iter()
        .chain(spec.writable_paths.iter())
        .chain(spec.denied_paths.iter())
        .chain(spec.write_denied_paths.iter())
        .chain(spec.unix_socket_connect.iter())
    {
        validate_path_no_nul(p)?;
    }

    let canonical_cwd = canonicalize_best_effort(&spec.cwd);
    let canonical_denied: Vec<PathBuf> = spec
        .denied_paths
        .iter()
        .map(|p| resolve_against_cwd(&spec.cwd, p))
        .collect();
    let canonical_writable: Vec<PathBuf> = spec
        .writable_paths
        .iter()
        .map(|p| resolve_against_cwd(&spec.cwd, p))
        .collect();

    for w in &canonical_writable {
        if let Some(d) = canonical_denied.iter().find(|d| paths_overlap(w, d)) {
            return Err(SandboxError::InvalidSpec(format!(
                "writable path `{}` overlaps denied path `{}`",
                w.display(),
                d.display()
            )));
        }
    }

    let mut read_write_set = BTreeSet::new();
    for w in canonical_writable {
        read_write_set.insert(w);
    }
    for env_key in ["TMPDIR", "BS_SESSION_TMPDIR"] {
        if let Some(val) = spec.env.get(env_key) {
            if val.starts_with("/tmp/bs-sess-") {
                let p = PathBuf::from(val);
                validate_path_no_nul(&p)?;
                let canon = canonicalize_best_effort(&p);
                if let Some(d) = canonical_denied.iter().find(|d| paths_overlap(&canon, d)) {
                    return Err(SandboxError::InvalidSpec(format!(
                        "session temp path `{}` overlaps denied path `{}`",
                        canon.display(),
                        d.display()
                    )));
                }
                read_write_set.insert(canon);
            }
        }
    }
    read_write_set.insert(PathBuf::from(LINUX_SESSION_TMP_PATTERN));

    let mut read_only_set = BTreeSet::new();
    for sys_path in LINUX_SYSTEM_RO_PATHS {
        let p = PathBuf::from(sys_path);
        if !canonical_denied.iter().any(|d| paths_overlap(&p, d))
            && !is_covered_by_set(&p, &read_write_set)
        {
            read_only_set.insert(p);
        }
    }

    if !canonical_denied
        .iter()
        .any(|d| paths_overlap(&canonical_cwd, d))
        && !is_covered_by_set(&canonical_cwd, &read_write_set)
    {
        read_only_set.insert(canonical_cwd);
    }

    for p in &spec.readable_paths {
        let resolved = resolve_against_cwd(&spec.cwd, p);
        if !canonical_denied.iter().any(|d| paths_overlap(&resolved, d))
            && !is_covered_by_set(&resolved, &read_write_set)
        {
            read_only_set.insert(resolved);
        }
    }

    // A write-denied path matters only where it meets a writable path; elsewhere it is not
    // writable anyway. A denied path stays out of the mount namespace altogether.
    let mut write_denied_set = BTreeSet::new();
    for p in &spec.write_denied_paths {
        let resolved = resolve_against_cwd(&spec.cwd, p);
        if canonical_denied.iter().any(|d| resolved.starts_with(d)) {
            continue;
        }
        if read_write_set
            .iter()
            .any(|rw| rw.as_os_str() != LINUX_SESSION_TMP_PATTERN && paths_overlap(&resolved, rw))
        {
            write_denied_set.insert(resolved);
        }
    }

    let mut socket_set = BTreeSet::new();
    for p in &spec.unix_socket_connect {
        let resolved = resolve_against_cwd(&spec.cwd, p);
        if !canonical_denied.iter().any(|d| resolved.starts_with(d)) {
            socket_set.insert(resolved);
        }
    }

    let denied_set: BTreeSet<PathBuf> = canonical_denied.into_iter().collect();

    Ok(LandlockRulesetSpec {
        abi_version: LINUX_LANDLOCK_ABI_VERSION,
        read_only_paths: read_only_set.into_iter().collect(),
        read_write_paths: read_write_set.into_iter().collect(),
        denied_paths: denied_set.into_iter().collect(),
        allow_network: spec.allow_network,
        enforce_net_tcp_connect: !spec.allow_network,
        write_denied_paths: write_denied_set.into_iter().collect(),
        unix_sockets: socket_set.into_iter().collect(),
    })
}

/// Builds `bubblewrap` (`bwrap`) CLI arguments implementing a [`LandlockRulesetSpec`].
///
/// `bwrap` applies mounts in order, so the read-only overlays of write-denied paths come after
/// every writable bind. A write-denied path that does not exist yet gets an empty read-only
/// `tmpfs`, so the child cannot create it either (for example a missing `.git/hooks`).
pub fn build_bwrap_args(
    ruleset: &LandlockRulesetSpec,
    canonical_cwd: &Path,
    program: &Path,
    args: &[String],
) -> Vec<String> {
    let mut bwrap_args = vec![
        "--die-with-parent".to_owned(),
        "--dev".to_owned(),
        "/dev".to_owned(),
        "--proc".to_owned(),
        "/proc".to_owned(),
        "--tmpfs".to_owned(),
        "/tmp".to_owned(),
    ];

    if ruleset.enforce_net_tcp_connect || !ruleset.allow_network {
        bwrap_args.push("--unshare-net".to_owned());
    }

    for ro in &ruleset.read_only_paths {
        let ro_str = ro.to_string_lossy().into_owned();
        let flag = if LINUX_SYSTEM_RO_PATHS.contains(&ro_str.as_str()) {
            "--ro-bind-try"
        } else {
            "--ro-bind"
        };
        bwrap_args.push(flag.to_owned());
        bwrap_args.push(ro_str.clone());
        bwrap_args.push(ro_str);
    }

    for rw in &ruleset.read_write_paths {
        let rw_str = rw.to_string_lossy();
        if rw_str == LINUX_SESSION_TMP_PATTERN {
            continue;
        }
        let owned = rw_str.into_owned();
        bwrap_args.push("--bind".to_owned());
        bwrap_args.push(owned.clone());
        bwrap_args.push(owned);
    }

    // Each listed socket alone. `connect()` needs no writable mount.
    for socket in &ruleset.unix_sockets {
        let owned = socket.to_string_lossy().into_owned();
        bwrap_args.push("--ro-bind-try".to_owned());
        bwrap_args.push(owned.clone());
        bwrap_args.push(owned);
    }

    for path in &ruleset.write_denied_paths {
        let owned = path.to_string_lossy().into_owned();
        if path.exists() {
            bwrap_args.push("--ro-bind".to_owned());
            bwrap_args.push(owned.clone());
            bwrap_args.push(owned);
        } else {
            bwrap_args.push("--tmpfs".to_owned());
            bwrap_args.push(owned.clone());
            bwrap_args.push("--remount-ro".to_owned());
            bwrap_args.push(owned);
        }
    }

    bwrap_args.push("--chdir".to_owned());
    bwrap_args.push(canonical_cwd.to_string_lossy().into_owned());
    bwrap_args.push("--".to_owned());
    bwrap_args.push(program.to_string_lossy().into_owned());
    bwrap_args.extend(args.iter().cloned());

    bwrap_args
}

fn paths_overlap(a: &Path, b: &Path) -> bool {
    a == b || a.starts_with(b) || b.starts_with(a)
}

fn is_covered_by_set(candidate: &Path, set: &BTreeSet<PathBuf>) -> bool {
    set.iter()
        .any(|p| candidate == p || candidate.starts_with(p))
}

fn validate_path_no_nul(path: &Path) -> Result<(), SandboxError> {
    if path.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(SandboxError::InvalidSpec(format!(
            "path contains NUL byte: {}",
            path.display()
        )));
    }
    Ok(())
}

/// Canonicalizes `path` even if leaf components do not exist yet (resolving `/var` -> `/private/var`).
pub fn canonicalize_best_effort(path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon;
    }

    let mut missing_tail: Vec<std::ffi::OsString> = Vec::new();
    let mut current = Some(path);
    while let Some(p) = current {
        if let Ok(canon) = std::fs::canonicalize(p) {
            let mut result = canon;
            for part in missing_tail.iter().rev() {
                result.push(part);
            }
            return normalize_lexical(&result);
        }
        if let Some(name) = p.file_name() {
            missing_tail.push(name.to_os_string());
        } else {
            break;
        }
        current = p.parent();
    }

    normalize_lexical(path)
}

fn resolve_against_cwd(cwd: &Path, path: &Path) -> PathBuf {
    let joined = if path.is_relative() {
        cwd.join(path)
    } else {
        path.to_path_buf()
    };
    canonicalize_best_effort(&joined)
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn is_path_denied(candidate: &Path, denied_paths: &[PathBuf]) -> bool {
    denied_paths
        .iter()
        .any(|d| candidate == d || candidate.starts_with(d))
}

/// Trims and lowercases a backend name; an empty value means "not set".
pub(crate) fn normalize_backend_choice(raw: Option<&str>) -> Option<String> {
    raw.map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| !v.is_empty())
}

fn validate_spec_and_program(spec: &SandboxSpec, program: &Path) -> Result<(), SandboxError> {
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
    Ok(())
}

fn escape_sbpl_path(path: &Path) -> Result<String, SandboxError> {
    let raw = path
        .to_str()
        .ok_or_else(|| SandboxError::InvalidSpec(format!("non-UTF-8 path: {}", path.display())))?;
    escape_sbpl_string(raw)
}

fn escape_sbpl_string(s: &str) -> Result<String, SandboxError> {
    if s.contains('\0') || s.contains('\n') || s.contains('\r') {
        return Err(SandboxError::InvalidSpec(
            "SBPL paths cannot contain NUL or newline characters".to_owned(),
        ));
    }
    Ok(s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn find_binary_in_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "macos")]
    use crate::policy::NoopScrubber;
    use anyhow::Result;
    use tempfile::TempDir;

    #[test]
    fn canonicalize_best_effort_resolves_nonexistent_children_on_macos() -> Result<()> {
        // On macOS /tmp is a link to /private/tmp. Not TMPDIR: the self-update build sets it to
        // a folder without a link in its path.
        #[cfg(target_os = "macos")]
        let tmp = tempfile::Builder::new().tempdir_in("/tmp")?;
        #[cfg(not(target_os = "macos"))]
        let tmp = TempDir::new()?;
        let non_existent = tmp.path().join("future_dir").join("secret.txt");
        let resolved = canonicalize_best_effort(&non_existent);
        let canon_tmp = std::fs::canonicalize(tmp.path())?;
        assert_eq!(resolved, canon_tmp.join("future_dir").join("secret.txt"));
        #[cfg(target_os = "macos")]
        {
            assert!(
                resolved.starts_with("/private/"),
                "expected macOS /tmp -> /private/tmp canonicalization, got {}",
                resolved.display()
            );
        }
        Ok(())
    }

    #[test]
    fn seatbelt_profile_canonicalizes_paths_and_enforces_denials_and_network() -> Result<()> {
        let tmp = TempDir::new()?;
        let fake_home = tmp.path().join("home");
        let fake_bs_home = fake_home.join(".bot-swarm");
        let worktree = tmp.path().join("worktree");
        std::fs::create_dir_all(fake_home.join(".ssh"))?;
        std::fs::create_dir_all(fake_bs_home.join("packages/local"))?;
        std::fs::create_dir_all(&worktree)?;

        let mut spec = SandboxSpec::new(&worktree);
        spec.writable_paths.push(worktree.clone());
        spec.denied_paths = SandboxSpec::default_denied_paths(&fake_home, &fake_bs_home);
        spec.allow_network = false;

        let sbpl = generate_seatbelt_profile(&spec)?;
        let canon_ssh = std::fs::canonicalize(fake_home.join(".ssh"))?;
        let canon_pkgs = std::fs::canonicalize(fake_bs_home.join("packages"))?;
        let canon_wt = std::fs::canonicalize(&worktree)?;

        assert!(sbpl.contains("(deny default)"));
        assert!(sbpl.contains("(deny network*)"));
        assert!(!sbpl.contains("(allow network"));
        assert!(sbpl.contains("(allow file-write* (literal \"/dev/null\"))"));
        // dyld needs to list `/` itself; the grant must stay a literal, never a subpath.
        assert!(sbpl.contains("(allow file-read-data (literal \"/\"))"));
        assert!(!sbpl.contains("(subpath \"/\")"));
        assert!(
            !sbpl.contains("(subpath \"/private/tmp\")"),
            "the shared temp directory is never granted as a whole"
        );
        assert!(sbpl.contains(&format!(
            "(allow file-read* file-write* (subpath \"{}\"))",
            canon_wt.display()
        )));
        assert!(sbpl.contains(&format!(
            "(deny file-read* file-read-metadata file-write* (subpath \"{}\"))",
            canon_ssh.display()
        )));
        assert!(sbpl.contains(&format!(
            "(deny file-read* file-read-metadata file-write* (subpath \"{}\"))",
            canon_pkgs.display()
        )));

        // Verify denial rules appear AFTER allow rules.
        let allow_pos = sbpl
            .find(&format!(
                "(allow file-read* file-write* (subpath \"{}\"))",
                canon_wt.display()
            ))
            .ok_or_else(|| anyhow::anyhow!("missing allow rule"))?;
        let deny_pos = sbpl
            .find(&format!(
                "(deny file-read* file-read-metadata file-write* (subpath \"{}\"))",
                canon_ssh.display()
            ))
            .ok_or_else(|| anyhow::anyhow!("missing deny rule"))?;
        assert!(deny_pos > allow_pos);

        // Enabling the network opens IP traffic only: never the blanket `(allow network*)`,
        // which would also open every Unix socket on the machine.
        spec.allow_network = true;
        let net_sbpl = generate_seatbelt_profile(&spec)?;
        assert!(net_sbpl.contains("(allow network-outbound (remote ip \"*:*\"))"));
        assert!(net_sbpl.contains("mDNSResponder"));
        assert!(!net_sbpl.contains("(allow network*)"));
        assert!(!net_sbpl.contains("(deny network*)"));
        Ok(())
    }

    #[test]
    fn seatbelt_profile_lists_unix_sockets_host_services_and_write_denies() -> Result<()> {
        let tmp = TempDir::new()?;
        let worktree = tmp.path().join("worktree");
        std::fs::create_dir_all(worktree.join(".git/hooks"))?;
        let canon = canonicalize_best_effort(&worktree);

        let mut spec = SandboxSpec::new(&worktree);
        spec.writable_paths.push(worktree.clone());
        spec.allow_network = true;
        let closed = generate_seatbelt_profile(&spec)?;
        assert!(closed.contains("(global-name \"com.apple.pasteboard.1\")"));
        assert!(closed.contains("(global-name \"com.apple.SecurityServer\")"));
        assert_eq!(
            closed.matches("unix-socket").count(),
            1,
            "only the DNS resolver socket is reachable by default"
        );

        spec.unix_socket_connect.push(worktree.join("broker.sock"));
        spec.unix_socket_dirs.push(worktree.clone());
        spec.write_denied_paths.push(worktree.join(".git/hooks"));
        spec.host_services = crate::policy::HostServices::ALL;
        let open = generate_seatbelt_profile(&spec)?;
        assert!(open.contains(&format!(
            "(allow network-outbound (remote unix-socket (path-literal \"{}/broker.sock\")))",
            canon.display()
        )));
        assert!(open.contains(&format!(
            "(allow network-bind network-inbound (local unix-socket (subpath \"{}\")))",
            canon.display()
        )));
        assert!(open.contains(&format!(
            "(deny file-write* (subpath \"{}/.git/hooks\"))",
            canon.display()
        )));
        assert!(!open.contains("(deny mach-lookup"));
        assert!(open.contains("(global-name \"com.apple.pasteboard.1\")"));
        Ok(())
    }

    /// Review-3 S-M6: mach services are an allowlist, never `(allow mach-lookup)` for all.
    #[test]
    fn seatbelt_mach_lookup_is_an_allowlist() -> Result<()> {
        let tmp = TempDir::new()?;
        let mut spec = SandboxSpec::new(tmp.path());
        let offline = generate_seatbelt_profile(&spec)?;
        assert!(
            !offline.lines().any(|l| l.trim() == "(allow mach-lookup)"),
            "mach-lookup must not be open to every service"
        );
        let allow_line = |sbpl: &str| {
            sbpl.lines()
                .find(|l| l.starts_with("(allow mach-lookup "))
                .map(ToOwned::to_owned)
                .unwrap_or_default()
        };
        let allowed = allow_line(&offline);
        for name in MACOS_BASE_MACH_SERVICES {
            assert!(allowed.contains(&format!("\"{name}\"")), "{name}");
        }
        for name in MACOS_NETWORK_MACH_SERVICES
            .iter()
            .chain(MACOS_KEYCHAIN_SERVICES)
            .chain(MACOS_CLIPBOARD_SERVICES)
            .chain(&["com.apple.coreservices.launchservicesd", "com.apple.tccd"])
        {
            assert!(!allowed.contains(name), "{name} must stay closed offline");
        }
        // The closed host services are also denied by name.
        assert!(offline.contains("(deny mach-lookup (global-name \"com.apple.pasteboard.1\")"));

        spec.allow_network = true;
        let online = allow_line(&generate_seatbelt_profile(&spec)?);
        assert!(online.contains("\"com.apple.trustd.agent\""));
        assert!(!online.contains("SecurityServer"));
        Ok(())
    }

    /// A service outside the allowlist (LaunchServices) is unreachable under Seatbelt, while
    /// user lookups and the network still work.
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn seatbelt_blocks_mach_services_outside_the_allowlist() -> Result<()> {
        let tmp = TempDir::new()?;
        let mut spec = SandboxSpec::new(tmp.path());
        spec.writable_paths.push(tmp.path().to_path_buf());
        spec.allow_network = true;
        let runner = KernelSandboxRunner::macos_seatbelt()?;
        let scrubber: Arc<dyn TextScrubber> = Arc::new(NoopScrubber);
        let sh = |script: &str| {
            let args = vec!["-c".to_owned(), script.to_owned()];
            let (runner, spec, scrubber) = (runner.clone(), spec.clone(), Arc::clone(&scrubber));
            async move {
                runner
                    .run_captured(&spec, Path::new("/bin/sh"), &args, scrubber)
                    .await
            }
        };
        let id = sh("/usr/bin/id -un").await?;
        if is_nested_seatbelt_eperm(&id) {
            eprintln!("skipping: running inside an outer Seatbelt sandbox");
            return Ok(());
        }
        assert_eq!(id.exit_code, Some(0), "user lookups work: {}", id.stderr);
        assert!(!id.stdout.trim().is_empty());

        // `lsappinfo front` asks LaunchServices for the front app. Outside the sandbox it
        // prints its ASN; with LaunchServices closed it gets nothing.
        if Path::new("/usr/bin/lsappinfo").exists() {
            let front = sh("/usr/bin/lsappinfo front").await?;
            assert!(
                !front.stdout.contains("ASN:"),
                "LaunchServices must be unreachable: {}",
                front.stdout
            );
        }
        Ok(())
    }

    #[test]
    fn seatbelt_proxy_mode_opens_only_listed_loopback_ports() -> Result<()> {
        let tmp = TempDir::new()?;
        let mut spec = SandboxSpec::new(tmp.path());
        spec.allow_network = true;
        spec.local_network_only = true;
        spec.loopback_ports = vec![45678, 5432, 45678];
        let sbpl = generate_seatbelt_profile(&spec)?;
        assert!(sbpl.contains("(allow network-outbound (remote ip \"localhost:45678\"))"));
        assert!(sbpl.contains("(allow network-outbound (remote ip \"localhost:5432\"))"));
        assert_eq!(sbpl.matches("localhost:45678").count(), 1);
        assert!(
            !sbpl.contains("localhost:*"),
            "all of loopback must not be open"
        );
        assert!(!sbpl.contains("network-bind (local ip"));
        assert!(!sbpl.contains("network-inbound (local ip"));
        assert!(!sbpl.contains("mDNSResponder"));
        Ok(())
    }

    #[tokio::test]
    async fn backend_that_cannot_enforce_the_spec_refuses_to_spawn() -> Result<()> {
        let tmp = TempDir::new()?;
        let mut spec = SandboxSpec::new(tmp.path());
        spec.allow_network = true;
        // The capability check runs before anything is executed, so the binary need not exist.
        // Refusing is the default on every platform.
        let runner = KernelSandboxRunner::nono_cli("/nonexistent/nono");
        let scrubber: Arc<dyn TextScrubber> = Arc::new(crate::policy::NoopScrubber);
        let err = match runner
            .spawn(&spec, Path::new("/bin/echo"), &[], scrubber)
            .await
        {
            Ok(_) => anyhow::bail!("a backend with capability gaps must not spawn"),
            Err(err) => err,
        };
        match err {
            SandboxError::UnsupportedByBackend { backend, gaps } => {
                assert_eq!(backend, "nono");
                assert!(gaps.iter().any(|g| g.contains("Unix sockets")));
                assert!(gaps.iter().any(|g| g.contains("host services")));
            }
            other => anyhow::bail!("unexpected error: {other}"),
        }
        Ok(())
    }

    /// The spec of a typical CLI turn: open network, a worktree with `.git/hooks`, the kernel
    /// session directory, the gateway and SSH proxy sockets next to the private SSH agent.
    fn linux_turn_spec(tmp: &Path) -> Result<(SandboxSpec, PathBuf, PathBuf)> {
        let worktree = tmp.join("worktree");
        let socket_dir = tmp.join("run/s/abc");
        let session_dir = socket_dir.join(".bs-security");
        std::fs::create_dir_all(worktree.join(".git/hooks"))?;
        std::fs::create_dir_all(&session_dir)?;
        let mut spec = SandboxSpec::new(&worktree);
        spec.allow_network = true;
        spec.writable_paths.push(worktree.clone());
        spec.readable_paths.push(session_dir.clone());
        spec.write_denied_paths.push(session_dir);
        spec.write_denied_paths.push(worktree.join(".git/hooks"));
        spec.write_denied_paths.push(worktree.join("missing/hooks"));
        spec.unix_socket_connect.push(socket_dir.join("gw.sock"));
        spec.unix_socket_connect.push(socket_dir.join("ssh.sock"));
        spec.unix_socket_dirs.push(worktree.clone());
        Ok((
            spec,
            canonicalize_best_effort(&worktree),
            canonicalize_best_effort(&socket_dir),
        ))
    }

    #[tokio::test]
    async fn linux_nono_refuses_a_turn_it_cannot_enforce() -> Result<()> {
        let tmp = TempDir::new()?;
        let (spec, _, _) = linux_turn_spec(tmp.path())?;
        let runner = KernelSandboxRunner::linux_nono("/nonexistent/nono");
        let scrubber: Arc<dyn TextScrubber> = Arc::new(crate::policy::NoopScrubber);
        match runner
            .spawn(&spec, Path::new("/bin/echo"), &[], scrubber)
            .await
        {
            Ok(_) => anyhow::bail!("Landlock through nono must not run a turn with gaps"),
            Err(SandboxError::UnsupportedByBackend { gaps, .. }) => {
                assert!(gaps.iter().any(|g| g.contains("read-only inside")));
                assert!(gaps.iter().any(|g| g.contains("Unix sockets")));
                assert!(gaps.iter().any(|g| g.contains("bwrap")), "{gaps:?}");
            }
            Err(other) => anyhow::bail!("unexpected error: {other}"),
        }
        Ok(())
    }

    #[test]
    fn bwrap_enforces_write_denies_and_binds_only_listed_sockets() -> Result<()> {
        let tmp = TempDir::new()?;
        let (mut spec, worktree, socket_dir) = linux_turn_spec(tmp.path())?;
        let runner = KernelSandboxRunner::linux_bwrap("/usr/bin/bwrap");
        assert!(
            runner.capabilities().gaps(&spec).is_empty(),
            "bwrap covers a turn in open network mode: {:?}",
            runner.capabilities().gaps(&spec)
        );
        spec.local_network_only = true;
        assert!(
            !runner.capabilities().gaps(&spec).is_empty(),
            "bwrap cannot limit the network to loopback, so proxy mode is refused"
        );
        spec.local_network_only = false;

        let inv = runner.build_invocation(&spec, Path::new("/bin/sh"), &[])?;
        let args = &inv.args;
        let triple = |flag: &str, path: &Path| {
            let p = path.to_string_lossy().into_owned();
            args.windows(3)
                .position(|w| w[0] == flag && w[1] == p && w[2] == p)
        };
        let rw = triple("--bind", &worktree).ok_or_else(|| anyhow::anyhow!("no worktree bind"))?;
        let hooks = triple("--ro-bind", &worktree.join(".git/hooks"))
            .ok_or_else(|| anyhow::anyhow!("no read-only bind of .git/hooks: {args:?}"))?;
        assert!(
            hooks > rw,
            "the read-only overlay must come after the writable bind"
        );
        let missing = worktree
            .join("missing/hooks")
            .to_string_lossy()
            .into_owned();
        assert!(
            args.windows(4)
                .any(|w| w == ["--tmpfs", &missing, "--remount-ro", &missing]),
            "a missing write-denied path is masked read-only: {args:?}"
        );
        // The session directory is not inside a writable path: it is only bound read-only.
        let session_dir = socket_dir.join(".bs-security");
        assert!(triple("--ro-bind", &session_dir).is_some());
        assert!(triple("--bind", &session_dir).is_none());

        for sock in ["gw.sock", "ssh.sock"] {
            assert!(triple("--ro-bind-try", &socket_dir.join(sock)).is_some());
        }
        let socket_dir_text = socket_dir.to_string_lossy().into_owned();
        assert!(
            !args.iter().any(|a| a == &socket_dir_text),
            "the socket directory itself must not be bound"
        );
        assert!(
            !args.iter().any(|a| a.ends_with("ssh-up.sock")),
            "the private SSH agent socket stays outside the mount namespace"
        );
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn seatbelt_filters_unix_sockets_write_denies_and_environment() -> Result<()> {
        let tmp = TempDir::new()?;
        let worktree = tmp.path().join("worktree");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(worktree.join(".git/hooks"))?;
        std::fs::create_dir_all(&outside)?;
        std::fs::write(worktree.join(".git/config"), "[core]\n")?;
        let listed = outside.join("listed.sock");
        let unlisted = outside.join("unlisted.sock");
        // Accept and close at once, so a client that connects sees end-of-file and exits.
        for sock in [&listed, &unlisted] {
            let listener = tokio::net::UnixListener::bind(sock)?;
            tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    drop(stream);
                }
            });
        }

        let mut spec = SandboxSpec::new(&worktree);
        spec.writable_paths.push(worktree.clone());
        spec.allow_network = true;
        spec.clear_env = true;
        spec.env.insert("BS_MARKER".to_owned(), "kept".to_owned());
        spec.unix_socket_connect.push(listed.clone());
        spec.write_denied_paths.push(worktree.join(".git/hooks"));
        spec.write_denied_paths.push(worktree.join(".git/config"));

        let runner = KernelSandboxRunner::macos_seatbelt()?;
        let scrubber: Arc<dyn TextScrubber> = Arc::new(NoopScrubber);
        let sh = |script: String| {
            let runner = runner.clone();
            let spec = spec.clone();
            let scrubber = Arc::clone(&scrubber);
            async move {
                runner
                    .run_captured(
                        &spec,
                        Path::new("/bin/sh"),
                        &["-c".to_owned(), script],
                        scrubber,
                    )
                    .await
            }
        };

        let probe = sh("echo ok".to_owned()).await?;
        if is_nested_seatbelt_eperm(&probe) {
            eprintln!("skipping: running inside an outer Seatbelt sandbox");
            return Ok(());
        }
        assert_eq!(probe.exit_code, Some(0), "stderr: {}", probe.stderr);

        let connect = |sock: &Path| format!("/usr/bin/nc -w 3 -U '{}' < /dev/null", sock.display());
        let ok = sh(connect(&listed)).await?;
        assert_eq!(
            ok.exit_code,
            Some(0),
            "listed socket must connect: {}",
            ok.stderr
        );
        let blocked = sh(connect(&unlisted)).await?;
        assert_ne!(
            blocked.exit_code,
            Some(0),
            "unlisted socket must be blocked"
        );

        let write_cfg = sh("echo x >> .git/config".to_owned()).await?;
        assert_ne!(
            write_cfg.exit_code,
            Some(0),
            ".git/config must be read-only"
        );
        let write_hook = sh("echo x > .git/hooks/pre-commit".to_owned()).await?;
        assert_ne!(
            write_hook.exit_code,
            Some(0),
            ".git/hooks must be read-only"
        );
        let normal = sh("cat .git/config > /dev/null && echo x > file.txt".to_owned()).await?;
        assert_eq!(normal.exit_code, Some(0), "stderr: {}", normal.stderr);

        let env = sh("/usr/bin/env".to_owned()).await?;
        assert!(env.stdout.contains("BS_MARKER=kept"));
        assert!(
            !env.stdout
                .lines()
                .any(|l| l.starts_with("HOME=") || l.starts_with("USER=")),
            "inherited variables must not reach the child: {}",
            env.stdout
        );
        Ok(())
    }

    #[test]
    fn seatbelt_profile_rejects_writable_inside_denied() -> Result<()> {
        let tmp = TempDir::new()?;
        let ssh = tmp.path().join(".ssh");
        std::fs::create_dir_all(&ssh)?;
        let mut spec = SandboxSpec::new(tmp.path());
        spec.denied_paths.push(ssh.clone());
        spec.writable_paths.push(ssh.join("authorized_keys"));

        match generate_seatbelt_profile(&spec) {
            Err(SandboxError::InvalidSpec(_)) => {}
            other => anyhow::bail!("expected InvalidSpec error, got {other:?}"),
        }
        Ok(())
    }

    #[test]
    fn nono_cli_builder_constructs_expected_arguments() -> Result<()> {
        let tmp = TempDir::new()?;
        let worktree = tmp.path().join("wt");
        let ro_dir = tmp.path().join("ro");
        let denied = tmp.path().join("vault");
        std::fs::create_dir_all(&worktree)?;
        std::fs::create_dir_all(&ro_dir)?;
        std::fs::create_dir_all(&denied)?;

        let mut spec = SandboxSpec::new(&worktree);
        spec.readable_paths.push(ro_dir.clone());
        spec.writable_paths.push(worktree.clone());
        spec.denied_paths.push(denied.clone());
        spec.allow_network = false;

        let runner = KernelSandboxRunner::nono_cli("/opt/homebrew/bin/nono");
        let inv =
            runner.build_invocation(&spec, Path::new("/usr/bin/git"), &["status".to_owned()])?;

        assert_eq!(inv.executable, PathBuf::from("/opt/homebrew/bin/nono"));
        assert!(inv.generated_sbpl.is_none());
        assert_eq!(inv.args[0], "run");
        assert!(inv.args.contains(&"--silent".to_owned()));
        assert!(inv.args.contains(&"--no-diagnostics".to_owned()));
        assert!(inv.args.contains(&"--no-audit".to_owned()));
        assert!(inv.args.contains(&"--no-rollback".to_owned()));
        assert!(inv.args.contains(&"--allow-cwd".to_owned()));
        assert!(inv.args.contains(&"--block-net".to_owned()));

        let canon_ro = std::fs::canonicalize(&ro_dir)?;
        let canon_wt = std::fs::canonicalize(&worktree)?;
        let canon_vault = std::fs::canonicalize(&denied)?;
        assert!(inv
            .args
            .windows(2)
            .any(|w| w == ["--read", &canon_ro.to_string_lossy()]));
        assert!(inv
            .args
            .windows(2)
            .any(|w| w == ["--allow", &canon_wt.to_string_lossy()]));
        assert!(!inv.args.iter().any(|a| a == &canon_vault.to_string_lossy()));

        // The deny list travels in a per-run profile passed with `--profile`.
        let profile = inv
            .nono_profile
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("nono invocation must carry a run profile"))?;
        assert!(inv
            .args
            .windows(2)
            .any(|w| w == ["--profile", &profile.path.to_string_lossy()]));
        assert!(profile
            .path
            .starts_with(canonicalize_best_effort(runner.nono_profile_dir())));
        assert_eq!(profile.json["extends"], NONO_BASE_PROFILE);
        let deny: Vec<String> = profile.json["filesystem"]["deny"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("filesystem.deny must be an array"))?
            .iter()
            .filter_map(|v| v.as_str().map(ToOwned::to_owned))
            .collect();
        assert!(deny.contains(&canon_vault.to_string_lossy().into_owned()));
        assert!(
            deny.contains(
                &canonicalize_best_effort(runner.nono_profile_dir())
                    .to_string_lossy()
                    .into_owned()
            ),
            "the profile directory itself must be denied: {deny:?}"
        );
        assert!(
            inv.args.iter().position(|a| a == "--profile")
                < inv.args.iter().position(|a| a == "--")
        );

        let sep = inv
            .args
            .iter()
            .position(|a| a == "--")
            .ok_or_else(|| anyhow::anyhow!("missing `--` separator"))?;
        assert_eq!(&inv.args[sep + 1..], &["/usr/bin/git", "status"]);
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn seatbelt_build_invocation_passes_inline_profile_and_target_args() -> Result<()> {
        let tmp = TempDir::new()?;
        let spec = SandboxSpec::new(tmp.path());
        let runner = KernelSandboxRunner::macos_seatbelt()?;
        let inv = runner.build_invocation(&spec, Path::new("/bin/echo"), &["hello".to_owned()])?;

        assert_eq!(inv.executable, PathBuf::from(MACOS_SANDBOX_EXEC_PATH));
        assert_eq!(inv.args[0], "-p");
        assert!(inv.generated_sbpl.is_some());
        assert_eq!(inv.args[2], "/bin/echo");
        assert_eq!(inv.args[3], "hello");
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn macos_seatbelt_enforces_rules_or_detects_nested_sandbox_eperm() -> Result<()> {
        let tmp = TempDir::new()?;
        let fake_home = tmp.path().join("home");
        let fake_bs_home = fake_home.join(".bot-swarm");
        let worktree = tmp.path().join("worktree");
        std::fs::create_dir_all(fake_home.join(".ssh"))?;
        std::fs::write(fake_home.join(".ssh").join("id_rsa"), "PRIVATE KEY")?;
        std::fs::create_dir_all(fake_bs_home.join("packages/local"))?;
        std::fs::create_dir_all(&worktree)?;

        let mut spec = SandboxSpec::new(&worktree);
        spec.writable_paths.push(worktree.clone());
        spec.denied_paths = SandboxSpec::default_denied_paths(&fake_home, &fake_bs_home);

        let runner = KernelSandboxRunner::macos_seatbelt()?;
        let scrubber: Arc<dyn TextScrubber> = Arc::new(NoopScrubber);

        // 1. Attempt to write inside allowed worktree.
        let allowed_out = runner
            .run_captured(
                &spec,
                Path::new("/bin/sh"),
                &[
                    "-c".to_owned(),
                    format!("echo ok > {}/hello.txt", worktree.display()),
                ],
                Arc::clone(&scrubber),
            )
            .await?;

        if is_nested_seatbelt_eperm(&allowed_out) {
            // Running inside an outer macOS Seatbelt sandbox (e.g. an agent's shell sandbox)
            // makes `sandbox_apply` fail with EPERM before the child runs. Nothing was
            // enforced or exercised, so skip the live assertions.
            eprintln!(
                "skipping live Seatbelt assertions: nested sandbox_apply EPERM ({})",
                allowed_out.stderr.trim()
            );
            return Ok(());
        }

        // `exit_code == None` means the child died from a signal. A SIGABRT before `main`
        // (empty stderr) means dyld could not start under the generated profile.
        assert_eq!(
            allowed_out.exit_code,
            Some(0),
            "expected allowed write to succeed (None = killed by signal, e.g. dyld abort \
             under the profile), stderr={}",
            allowed_out.stderr
        );
        assert_eq!(
            std::fs::read_to_string(worktree.join("hello.txt"))?.trim(),
            "ok"
        );

        // 2. Attempt to read ~/.ssh/id_rsa -> must fail with a sandbox denial. Checking the
        //    exit code and the EPERM message (not just "non-zero") keeps the test from
        //    passing when the shell crashes for an unrelated reason.
        let ssh_out = runner
            .run_captured(
                &spec,
                Path::new("/bin/sh"),
                &[
                    "-c".to_owned(),
                    format!("cat {}/.ssh/id_rsa", fake_home.display()),
                ],
                Arc::clone(&scrubber),
            )
            .await?;
        assert_eq!(ssh_out.exit_code, Some(1), "stderr={}", ssh_out.stderr);
        assert!(
            ssh_out.stderr.contains("Operation not permitted"),
            "expected EPERM from Seatbelt, stderr={}",
            ssh_out.stderr
        );
        assert!(!ssh_out.stdout.contains("PRIVATE KEY"));

        // 3. Attempt to write into ~/.bot-swarm/packages/local/pwn -> must fail.
        let pkg_out = runner
            .run_captured(
                &spec,
                Path::new("/bin/sh"),
                &[
                    "-c".to_owned(),
                    format!("touch {}/packages/local/pwn", fake_bs_home.display()),
                ],
                scrubber,
            )
            .await?;
        assert_eq!(pkg_out.exit_code, Some(1), "stderr={}", pkg_out.stderr);
        assert!(
            pkg_out.stderr.contains("Operation not permitted"),
            "expected EPERM from Seatbelt, stderr={}",
            pkg_out.stderr
        );
        assert!(!fake_bs_home.join("packages/local/pwn").exists());

        Ok(())
    }

    /// Runs `runner` against a worktree that contains a fake `.ssh/id_rsa` and an `.env`
    /// file, both on the deny list while the worktree itself is granted read+write.
    ///
    /// Returns `Ok(false)` when the host cannot apply a nested sandbox (the test then skips).
    #[cfg(target_os = "macos")]
    async fn assert_denied_paths_inside_grant_are_blocked(
        runner: &KernelSandboxRunner,
    ) -> Result<bool> {
        let tmp = TempDir::new()?;
        let worktree = tmp.path().join("worktree");
        let fake_ssh = worktree.join(".ssh");
        std::fs::create_dir_all(&fake_ssh)?;
        std::fs::write(fake_ssh.join("id_rsa"), "PRIVATE KEY")?;
        std::fs::write(worktree.join(".env"), "TOKEN=hunter2")?;
        std::fs::write(worktree.join("README.md"), "readable")?;

        let mut spec = SandboxSpec::new(&worktree);
        spec.readable_paths.push(worktree.clone());
        spec.writable_paths.push(worktree.clone());
        spec.denied_paths.push(fake_ssh.clone());
        spec.denied_paths.push(worktree.join(".env"));
        let scrubber: Arc<dyn TextScrubber> = Arc::new(NoopScrubber);
        let sh = |cmd: String| vec!["-c".to_owned(), cmd];

        // 1. Allowed: read a granted file and write inside the granted worktree.
        let allowed = runner
            .run_captured(
                &spec,
                Path::new("/bin/sh"),
                &sh(format!(
                    "cat {wt}/README.md && echo ok > {wt}/hello.txt",
                    wt = worktree.display()
                )),
                Arc::clone(&scrubber),
            )
            .await?;
        if is_nested_seatbelt_eperm(&allowed) {
            eprintln!(
                "skipping live deny-list assertions: nested sandbox_apply EPERM ({})",
                allowed.stderr.trim()
            );
            return Ok(false);
        }
        assert_eq!(
            allowed.exit_code,
            Some(0),
            "allowed read/write must succeed, stderr={}",
            allowed.stderr
        );
        assert!(allowed.stdout.contains("readable"));
        assert_eq!(
            std::fs::read_to_string(worktree.join("hello.txt"))?.trim(),
            "ok"
        );

        // 2. Denied inside the grant: the key, the directory listing, and the .env file.
        for cmd in [
            format!("cat {}/id_rsa", fake_ssh.display()),
            format!("ls {}", fake_ssh.display()),
            format!("cat {}/.env", worktree.display()),
            format!("echo pwn > {}/id_rsa", fake_ssh.display()),
        ] {
            let out = runner
                .run_captured(
                    &spec,
                    Path::new("/bin/sh"),
                    &sh(cmd.clone()),
                    Arc::clone(&scrubber),
                )
                .await?;
            assert_ne!(
                out.exit_code,
                Some(0),
                "`{cmd}` must fail, stdout={}",
                out.stdout
            );
            assert!(
                out.stderr.contains("Operation not permitted"),
                "`{cmd}` must fail with a sandbox EPERM, stderr={}",
                out.stderr
            );
            assert!(!out.stdout.contains("PRIVATE KEY") && !out.stdout.contains("hunter2"));
        }
        assert_eq!(
            std::fs::read_to_string(fake_ssh.join("id_rsa"))?,
            "PRIVATE KEY"
        );
        Ok(true)
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn nono_enforces_denied_paths_inside_granted_worktree() -> Result<()> {
        let Some(nono) = find_binary_in_path("nono")
            .or_else(|| Some(PathBuf::from("/opt/homebrew/bin/nono")).filter(|p| p.is_file()))
        else {
            eprintln!("skipping: `nono` is not installed");
            return Ok(());
        };
        let profiles = TempDir::new()?;
        // This test covers the deny list only; nono cannot enforce the other rules of the spec.
        let runner = KernelSandboxRunner::nono_cli(nono)
            .with_nono_profile_dir(profiles.path())
            .with_capability_enforcement(false);
        if assert_denied_paths_inside_grant_are_blocked(&runner).await? {
            // Per-run profiles are removed once the child finishes.
            let leftover = std::fs::read_dir(profiles.path())?.count();
            assert_eq!(
                leftover, 0,
                "per-run nono profiles must be deleted after the run"
            );
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn seatbelt_enforces_denied_paths_inside_granted_worktree() -> Result<()> {
        let runner = KernelSandboxRunner::macos_seatbelt()?;
        assert_denied_paths_inside_grant_are_blocked(&runner).await?;
        Ok(())
    }

    #[test]
    fn landlock_ruleset_separates_ro_rw_paths_and_configures_net_tcp_connect() -> Result<()> {
        let tmp = TempDir::new()?;
        let fake_home = tmp.path().join("home");
        let fake_bs_home = fake_home.join(".bot-swarm");
        let worktree = tmp.path().join("worktree");
        let docs_ro = tmp.path().join("docs");
        std::fs::create_dir_all(fake_home.join(".ssh"))?;
        std::fs::create_dir_all(fake_home.join(".aws"))?;
        std::fs::create_dir_all(fake_home.join(".gnupg"))?;
        std::fs::create_dir_all(fake_bs_home.join("packages"))?;
        std::fs::create_dir_all(fake_bs_home.join("vault"))?;
        std::fs::create_dir_all(&worktree)?;
        std::fs::create_dir_all(&docs_ro)?;

        let mut spec = SandboxSpec::new(&worktree);
        spec.readable_paths.push(docs_ro.clone());
        spec.writable_paths.push(worktree.clone());
        spec.denied_paths = SandboxSpec::default_denied_paths(&fake_home, &fake_bs_home);
        spec.allow_network = false;

        let ruleset = generate_landlock_ruleset_spec(&spec)?;
        assert_eq!(ruleset.abi_version, LINUX_LANDLOCK_ABI_VERSION);
        assert!(!ruleset.allow_network);
        assert!(ruleset.enforce_net_tcp_connect);

        // Standard Linux system RO paths are present.
        for sys in LINUX_SYSTEM_RO_PATHS {
            assert!(
                ruleset.read_only_paths.contains(&PathBuf::from(sys)),
                "missing system RO path {sys}"
            );
        }

        let canon_ro = std::fs::canonicalize(&docs_ro)?;
        let canon_wt = std::fs::canonicalize(&worktree)?;
        assert!(ruleset.read_only_paths.contains(&canon_ro));
        assert!(!ruleset.read_only_paths.contains(&canon_wt));
        assert!(ruleset.read_write_paths.contains(&canon_wt));
        assert!(ruleset
            .read_write_paths
            .contains(&PathBuf::from("/tmp/bs-sess-*")));

        // Denied paths never appear in RO or RW.
        for denied in &ruleset.denied_paths {
            assert!(!ruleset.read_only_paths.contains(denied));
            assert!(!ruleset.read_write_paths.contains(denied));
        }

        // Enabling network disables net_tcp_connect restriction.
        spec.allow_network = true;
        let net_ruleset = generate_landlock_ruleset_spec(&spec)?;
        assert!(net_ruleset.allow_network);
        assert!(!net_ruleset.enforce_net_tcp_connect);

        // Verify LinuxLandlock backend invocation construction with bwrap & nono drivers.
        spec.allow_network = false;
        let bwrap_runner = KernelSandboxRunner::linux_bwrap("/usr/bin/bwrap");
        assert_eq!(bwrap_runner.name(), "linux_landlock");
        let bwrap_inv = bwrap_runner.build_invocation(
            &spec,
            Path::new("/usr/bin/git"),
            &["status".to_owned()],
        )?;
        assert_eq!(bwrap_inv.executable, PathBuf::from("/usr/bin/bwrap"));
        assert!(bwrap_inv.args.contains(&"--unshare-net".to_owned()));
        assert!(bwrap_inv.args.contains(&"--tmpfs".to_owned()));
        assert!(bwrap_inv.generated_landlock.is_some());
        assert!(bwrap_inv.generated_sbpl.is_none());

        Ok(())
    }

    #[test]
    fn landlock_ruleset_rejects_writable_overlapping_denied_paths() -> Result<()> {
        let tmp = TempDir::new()?;
        let fake_home = tmp.path().join("home");
        let fake_bs_home = fake_home.join(".bot-swarm");
        let worktree = tmp.path().join("worktree");
        std::fs::create_dir_all(fake_home.join(".ssh"))?;
        std::fs::create_dir_all(fake_home.join(".aws"))?;
        std::fs::create_dir_all(fake_home.join(".gnupg"))?;
        std::fs::create_dir_all(fake_bs_home.join("packages/local"))?;
        std::fs::create_dir_all(fake_bs_home.join("vault"))?;
        std::fs::create_dir_all(&worktree)?;

        let denied = SandboxSpec::default_denied_paths(&fake_home, &fake_bs_home);

        // 1. Writable path inside ~/.ssh -> rejected.
        let mut ssh_spec = SandboxSpec::new(&worktree);
        ssh_spec.denied_paths = denied.clone();
        ssh_spec
            .writable_paths
            .push(fake_home.join(".ssh").join("id_ed25519"));
        assert!(matches!(
            generate_landlock_ruleset_spec(&ssh_spec),
            Err(SandboxError::InvalidSpec(_))
        ));

        // 2. Writable path inside ~/.bot-swarm/packages -> rejected.
        let mut pkg_spec = SandboxSpec::new(&worktree);
        pkg_spec.denied_paths = denied.clone();
        pkg_spec
            .writable_paths
            .push(fake_bs_home.join("packages/local"));
        assert!(matches!(
            generate_landlock_ruleset_spec(&pkg_spec),
            Err(SandboxError::InvalidSpec(_))
        ));

        // 3. Writable path is parent of denied path (~/.bot-swarm covering vault/packages) -> rejected.
        let mut parent_spec = SandboxSpec::new(&worktree);
        parent_spec.denied_paths = denied;
        parent_spec.writable_paths.push(fake_bs_home);
        assert!(matches!(
            generate_landlock_ruleset_spec(&parent_spec),
            Err(SandboxError::InvalidSpec(_))
        ));

        Ok(())
    }

    fn test_profile(path: PathBuf) -> NonoRunProfile {
        NonoRunProfile {
            path,
            json: serde_json::json!({ "extends": "default", "filesystem": { "deny": ["/x"] } }),
        }
    }

    /// review-3 S-TESTS: the per-run `nono` profile is written `0600` with `O_EXCL` into a
    /// directory that is tightened to `0700`, and removed when its guard drops.
    #[tokio::test]
    async fn nono_profile_is_private_exclusive_and_removed_on_drop() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let tmp = TempDir::new()?;
        let dir = tmp.path().join("profiles");
        std::fs::create_dir_all(&dir)?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755))?;
        let path = dir.join("run-1.json");

        let guard = write_nono_profile(&test_profile(path.clone())).await?;
        assert_eq!(
            std::fs::metadata(&path)?.permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(&dir)?.permissions().mode() & 0o777,
            0o700,
            "a group/world-accessible profile directory is tightened"
        );
        let written: serde_json::Value = serde_json::from_slice(&std::fs::read(&path)?)?;
        assert_eq!(written["extends"], "default");

        // A second write to the same path (or a file planted there) is refused, not followed.
        assert!(write_nono_profile(&test_profile(path.clone()))
            .await
            .is_err());
        drop(guard);
        assert!(!path.exists(), "the profile is removed with its guard");

        // A symlink planted at the profile path is not followed.
        let target = tmp.path().join("elsewhere.json");
        std::os::unix::fs::symlink(&target, &path)?;
        assert!(write_nono_profile(&test_profile(path.clone()))
            .await
            .is_err());
        assert!(!target.exists());
        Ok(())
    }

    /// review-3 S-TESTS: a profile directory owned by another user is refused, and the file
    /// already created in it is removed. `/tmp` belongs to root, so this runs as any other user.
    #[tokio::test]
    async fn nono_profile_in_a_directory_owned_by_another_user_is_refused() -> Result<()> {
        // SAFETY: `geteuid` has no preconditions.
        if unsafe { libc::geteuid() } == 0 {
            eprintln!("skipping: running as root, /tmp is our own directory");
            return Ok(());
        }
        let dir = Path::new("/tmp");
        let dir_uid = std::os::unix::fs::MetadataExt::uid(&std::fs::metadata(dir)?);
        // SAFETY: `geteuid` has no preconditions.
        if dir_uid == unsafe { libc::geteuid() } {
            eprintln!("skipping: /tmp is owned by this user");
            return Ok(());
        }
        let path = dir.join(format!(
            "bs-nono-owner-test-{}.json",
            ulid::Ulid::new().to_string().to_lowercase()
        ));
        match write_nono_profile(&test_profile(path.clone())).await {
            Ok(_) => anyhow::bail!("a profile in another user's directory must be refused"),
            Err(SandboxError::InvalidSpec(msg)) => {
                assert!(msg.contains("owned by another user"), "{msg}");
            }
            Err(other) => anyhow::bail!("unexpected error: {other}"),
        }
        assert!(!path.exists(), "the refused profile file is removed");
        Ok(())
    }

    /// Finds a `bwrap` that can create namespaces here, or explains why not.
    #[cfg(target_os = "linux")]
    fn usable_bwrap() -> std::result::Result<PathBuf, String> {
        let path = ["/usr/bin/bwrap", "/bin/bwrap", "/usr/local/bin/bwrap"]
            .iter()
            .map(PathBuf::from)
            .find(|p| p.is_file())
            .ok_or_else(|| "bwrap is not installed".to_owned())?;
        let probe = std::process::Command::new(&path)
            .args(["--ro-bind", "/", "/", "--", "/bin/true"])
            .output()
            .map_err(|e| format!("cannot run bwrap: {e}"))?;
        if probe.status.success() {
            Ok(path)
        } else {
            Err(format!(
                "bwrap cannot create a namespace here: {}",
                String::from_utf8_lossy(&probe.stderr).trim()
            ))
        }
    }

    /// review-3 S-TESTS: runs real commands under the Linux `bwrap` backend and checks what it
    /// enforces: the worktree is writable, a write-denied path inside it is not, a host path
    /// that is not granted does not exist for the child, and `allow_network = false` leaves
    /// only loopback. Skips where `bwrap` cannot run, unless `BS_REQUIRE_BWRAP_TEST=1` (CI).
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn linux_bwrap_enforces_grants_write_denies_and_network_at_runtime() -> Result<()> {
        let bwrap = match usable_bwrap() {
            Ok(path) => path,
            Err(reason) if std::env::var_os("BS_REQUIRE_BWRAP_TEST").is_none() => {
                eprintln!("skipping live bwrap assertions: {reason}");
                return Ok(());
            }
            Err(reason) => anyhow::bail!("BS_REQUIRE_BWRAP_TEST is set but {reason}"),
        };
        let tmp = TempDir::new()?;
        let worktree = tmp.path().join("worktree");
        let hooks = worktree.join(".git/hooks");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&hooks)?;
        std::fs::create_dir_all(&outside)?;
        std::fs::write(outside.join("id_rsa"), "PRIVATE KEY")?;

        let mut spec = SandboxSpec::new(&worktree);
        spec.writable_paths.push(worktree.clone());
        spec.write_denied_paths.push(hooks.clone());
        spec.allow_network = false;

        let runner = KernelSandboxRunner::linux_bwrap(bwrap);
        let gaps = runner.capabilities().gaps(&spec);
        assert!(gaps.is_empty(), "bwrap must cover this spec: {gaps:?}");
        let scrubber: Arc<dyn TextScrubber> = Arc::new(crate::policy::NoopScrubber);
        let sh = |script: String| {
            let runner = runner.clone();
            let spec = spec.clone();
            let scrubber = Arc::clone(&scrubber);
            async move {
                runner
                    .run_captured(
                        &spec,
                        Path::new("/bin/sh"),
                        &["-c".to_owned(), script],
                        scrubber,
                    )
                    .await
            }
        };

        let wt = canonicalize_best_effort(&worktree);
        let ok = sh(format!("echo ok > {}/hello.txt", wt.display())).await?;
        assert_eq!(ok.exit_code, Some(0), "stderr={}", ok.stderr);
        assert_eq!(
            std::fs::read_to_string(worktree.join("hello.txt"))?.trim(),
            "ok"
        );

        let hook = canonicalize_best_effort(&hooks).join("pre-commit");
        let denied = sh(format!("echo pwn > {}", hook.display())).await?;
        assert_ne!(denied.exit_code, Some(0), "write into .git/hooks must fail");
        assert!(
            denied.stderr.contains("Read-only file system"),
            "stderr={}",
            denied.stderr
        );
        assert!(!hooks.join("pre-commit").exists());

        let secret = canonicalize_best_effort(&outside).join("id_rsa");
        let read = sh(format!("cat {}", secret.display())).await?;
        assert_ne!(
            read.exit_code,
            Some(0),
            "a path outside the grants must not be readable"
        );
        assert!(!read.stdout.contains("PRIVATE KEY"));

        let escape = sh(format!("echo x > {}/dropped", outside.display())).await?;
        assert_ne!(escape.exit_code, Some(0));
        assert!(!outside.join("dropped").exists());

        // `--unshare-net`: only a loopback interface exists in the child.
        let net = sh("cat /proc/net/dev".to_owned()).await?;
        assert_eq!(net.exit_code, Some(0), "stderr={}", net.stderr);
        let ifaces: Vec<&str> = net
            .stdout
            .lines()
            .skip(2)
            .filter_map(|l| l.split(':').next())
            .map(str::trim)
            .collect();
        assert_eq!(ifaces, ["lo"], "{}", net.stdout);
        Ok(())
    }
}
