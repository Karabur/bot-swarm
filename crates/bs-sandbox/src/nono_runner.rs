//! Kernel-enforced sandbox runner supporting external `nono` CLI and built-in macOS Seatbelt.

use std::collections::{BTreeSet, HashMap};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::process::Command;

use crate::policy::{
    BoxFuture, SandboxError, SandboxRunner, SandboxSpec, SandboxedChild, SandboxedOutput,
    TextScrubber,
};

/// Default location of the built-in macOS Seatbelt profile executor.
pub const MACOS_SANDBOX_EXEC_PATH: &str = "/usr/bin/sandbox-exec";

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
}

/// Concrete command-line invocation constructed for a [`SandboxSpec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxInvocation {
    /// Outer wrapper binary to execute (`nono` or `sandbox-exec`).
    pub executable: PathBuf,
    /// Arguments passed directly to `executable` (never routed through `sh -c`).
    pub args: Vec<String>,
    /// Working directory for the spawned process.
    pub cwd: PathBuf,
    /// Environment variables applied to the spawned process.
    pub env: HashMap<String, String>,
    /// Generated macOS Seatbelt SBPL profile when using [`KernelSandboxBackend::MacOsSeatbelt`].
    pub generated_sbpl: Option<String>,
}

/// OS-kernel sandbox runner implementing [`SandboxRunner`].
///
/// Supports:
/// 1. External `nono` CLI wrapper (`nono run ...`) when `nono` is installed on `PATH`.
/// 2. Built-in macOS Seatbelt enforcement (`/usr/bin/sandbox-exec -p <sbpl>`) with zero
///    external binary dependencies (`NFR-U3`).
#[derive(Debug, Clone)]
pub struct KernelSandboxRunner {
    backend: KernelSandboxBackend,
}

impl KernelSandboxRunner {
    /// Creates a runner backed by an explicit [`KernelSandboxBackend`].
    pub fn with_backend(backend: KernelSandboxBackend) -> Self {
        Self { backend }
    }

    /// Creates a runner wrapping an external `nono` binary path.
    pub fn nono_cli(binary_path: impl Into<PathBuf>) -> Self {
        Self {
            backend: KernelSandboxBackend::NonoCli {
                binary_path: binary_path.into(),
            },
        }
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
        Ok(Self {
            backend: KernelSandboxBackend::MacOsSeatbelt { sandbox_exec_path },
        })
    }

    /// Auto-detects the best available kernel sandbox backend on the host.
    ///
    /// Prefers external `nono` on `PATH` when available, falling back to built-in macOS
    /// Seatbelt (`/usr/bin/sandbox-exec`) on macOS.
    pub fn auto_detect() -> Result<Self, SandboxError> {
        if let Some(nono_path) = find_binary_in_path("nono") {
            return Ok(Self::nono_cli(nono_path));
        }

        #[cfg(target_os = "macos")]
        {
            let seatbelt = PathBuf::from(MACOS_SANDBOX_EXEC_PATH);
            if seatbelt.exists() {
                return Ok(Self {
                    backend: KernelSandboxBackend::MacOsSeatbelt {
                        sandbox_exec_path: seatbelt,
                    },
                });
            }
        }

        Err(SandboxError::UnsupportedPlatform(
            "neither `nono` on PATH nor `/usr/bin/sandbox-exec` was found".to_owned(),
        ))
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
                let nono_args = build_nono_cli_args(spec, &canonical_cwd, program, args)?;
                Ok(SandboxInvocation {
                    executable: binary_path.clone(),
                    args: nono_args,
                    cwd: canonical_cwd,
                    env: spec.env.clone(),
                    generated_sbpl: None,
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
                    generated_sbpl: Some(sbpl),
                })
            }
        }
    }
}

impl SandboxRunner for KernelSandboxRunner {
    fn name(&self) -> &'static str {
        match &self.backend {
            KernelSandboxBackend::NonoCli { .. } => "nono",
            #[cfg(target_os = "macos")]
            KernelSandboxBackend::MacOsSeatbelt { .. } => "macos_seatbelt",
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
            let invocation = self.build_invocation(spec, program, args)?;
            let mut cmd = Command::new(&invocation.executable);
            cmd.args(&invocation.args)
                .current_dir(&invocation.cwd)
                .envs(&invocation.env)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());

            tracing::debug!(
                backend = self.name(),
                executable = %invocation.executable.display(),
                cwd = %invocation.cwd.display(),
                "spawning kernel-sandboxed child process"
            );

            let child = cmd.spawn().map_err(|source| SandboxError::SpawnFailed {
                program: invocation.executable.display().to_string(),
                source,
            })?;

            Ok(SandboxedChild::from_child(child, scrubber))
        })
    }
}

/// Returns `true` when `sandbox-exec` failed because macOS forbids nested `sandbox_init`.
pub fn is_nested_seatbelt_eperm(output: &SandboxedOutput) -> bool {
    if output.exit_code == Some(0) {
        return false;
    }
    output.stderr.contains("sandbox_apply: Operation not permitted")
        || (output.stderr.contains("sandbox_init")
            && output.stderr.contains("Operation not permitted"))
}

/// Generates a macOS Seatbelt SBPL profile enforcing [`SandboxSpec`].
///
/// - Default-denies all operations (`(deny default)`).
/// - Grants read-only access to standard macOS system toolchains and libraries plus
///   `spec.readable_paths` and `spec.cwd`.
/// - Restricts `file-write*` strictly to canonicalized `spec.writable_paths`, `/private/tmp`,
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
        if let Some(d) = canonical_denied.iter().find(|d| w == *d || w.starts_with(d)) {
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
        "(allow mach-lookup)".to_owned(),
        "(allow ipc-posix-shm*)".to_owned(),
        "(allow file-read-metadata)".to_owned(),
        String::new(),
        ";; System runtime, shared libraries, and toolchain binaries (read-only)".to_owned(),
    ];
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

    lines.push("(allow file-read* (literal \"/dev/null\") (literal \"/dev/zero\") (literal \"/dev/random\") (literal \"/dev/urandom\") (literal \"/dev/tty\") (literal \"/dev/dtracehelper\") (regex #\"^/dev/fd/\"))".to_owned());
    lines.push(String::new());

    lines.push(";; Network policy".to_owned());
    if spec.allow_network {
        lines.push("(allow network*)".to_owned());
    } else {
        lines.push("(deny network*)".to_owned());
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

    lines.push(";; Restricted writable paths (+ /private/tmp and /dev/null)".to_owned());
    lines.push("(allow file-write* (literal \"/dev/null\"))".to_owned());
    lines.push("(allow file-read* file-write* (subpath \"/private/tmp\"))".to_owned());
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

    lines.push(";; Explicit denials (placed last so they override broader readable/cwd grants)".to_owned());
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

    Ok(lines.join("\n"))
}

/// Constructs explicit `nono run ...` CLI arguments for a [`SandboxSpec`].
pub fn build_nono_cli_args(
    spec: &SandboxSpec,
    canonical_cwd: &Path,
    program: &Path,
    args: &[String],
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
        "--allow-cwd".to_owned(),
        "--workdir".to_owned(),
        canonical_cwd.to_string_lossy().into_owned(),
    ];

    if !spec.allow_network {
        nono_args.push("--block-net".to_owned());
    }

    for p in &spec.readable_paths {
        let resolved = resolve_against_cwd(&spec.cwd, p);
        if is_path_denied(&resolved, &canonical_denied) {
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

    nono_args.push("--".to_owned());
    nono_args.push(program.to_string_lossy().into_owned());
    nono_args.extend(args.iter().cloned());

    Ok(nono_args)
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
    use crate::policy::NoopScrubber;
    use anyhow::Result;
    use tempfile::TempDir;

    #[test]
    fn canonicalize_best_effort_resolves_nonexistent_children_on_macos() -> Result<()> {
        let tmp = TempDir::new()?;
        let non_existent = tmp.path().join("future_dir").join("secret.txt");
        let resolved = canonicalize_best_effort(&non_existent);
        let canon_tmp = std::fs::canonicalize(tmp.path())?;
        assert_eq!(resolved, canon_tmp.join("future_dir").join("secret.txt"));
        #[cfg(target_os = "macos")]
        {
            assert!(
                resolved.starts_with("/private/"),
                "expected macOS /var -> /private/var canonicalization, got {}",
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
        assert!(!sbpl.contains("(allow network*)"));
        assert!(sbpl.contains("(allow file-write* (literal \"/dev/null\"))"));
        assert!(sbpl.contains("(allow file-read* file-write* (subpath \"/private/tmp\"))"));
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
            .find(&format!("(allow file-read* file-write* (subpath \"{}\"))", canon_wt.display()))
            .ok_or_else(|| anyhow::anyhow!("missing allow rule"))?;
        let deny_pos = sbpl
            .find(&format!(
                "(deny file-read* file-read-metadata file-write* (subpath \"{}\"))",
                canon_ssh.display()
            ))
            .ok_or_else(|| anyhow::anyhow!("missing deny rule"))?;
        assert!(deny_pos > allow_pos);

        // Enabling network switches to (allow network*).
        spec.allow_network = true;
        let net_sbpl = generate_seatbelt_profile(&spec)?;
        assert!(net_sbpl.contains("(allow network*)"));
        assert!(!net_sbpl.contains("(deny network*)"));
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
        let inv = runner.build_invocation(
            &spec,
            Path::new("/usr/bin/git"),
            &["status".to_owned()],
        )?;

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
        assert!(!inv
            .args
            .iter()
            .any(|a| a == &canon_vault.to_string_lossy()));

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
        let inv = runner.build_invocation(
            &spec,
            Path::new("/bin/echo"),
            &["hello".to_owned()],
        )?;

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
            // Running inside an outer macOS Seatbelt sandbox (e.g. Antigravity agent sandbox)
            // forbids nested `sandbox_apply`. Verify we detected it cleanly and skip live assertions.
            return Ok(());
        }

        assert_eq!(
            allowed_out.exit_code,
            Some(0),
            "expected allowed write to succeed, stderr={}",
            allowed_out.stderr
        );
        assert_eq!(
            std::fs::read_to_string(worktree.join("hello.txt"))?.trim(),
            "ok"
        );

        // 2. Attempt to read ~/.ssh/id_rsa -> must fail.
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
        assert_ne!(ssh_out.exit_code, Some(0));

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
        assert_ne!(pkg_out.exit_code, Some(0));
        assert!(!fake_bs_home.join("packages/local/pwn").exists());

        Ok(())
    }
}
