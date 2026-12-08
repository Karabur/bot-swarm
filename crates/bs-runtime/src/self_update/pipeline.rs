//! The build of a self-update: a fixed pipeline that Core runs in its own sandbox.
//!
//! The Bot chooses nothing here but the commit. Core copies the commit into its own build
//! area, and runs the repository's packaging script there under a sandbox that has:
//!
//! - no network;
//! - an empty environment (no token, no key, no user `HOME`);
//! - write access to the build area only;
//! - read access to the toolchain only.
//!
//! Dependencies come from the build area's own caches (a cargo registry and an npm cache).
//! A fetch step fills them before the build: `cargo fetch --locked` and
//! `npm ci --ignore-scripts`. These steps run no code from the commit, and they get the
//! network only when a lock file names a package that is not cached yet. A commit that
//! brings its own cargo or npm configuration gets no network at all.
//!
//! The build runs code from the commit (`build.rs`, proc macros, build scripts) before the
//! user has seen the diff. That is why it runs in the sandbox, and why its output is kept
//! apart:
//!
//! ```text
//! <Bot Swarm home>/self-dev/trusted/   state made by approved builds only
//! <Bot Swarm home>/self-dev/work/      copy-on-write clone of `trusted` for one request
//! ```
//!
//! An approved build promotes `work` to `trusted`. A rejected or failed build deletes `work`,
//! so nothing that unapproved code wrote can reach a later build.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bs_sandbox::{canonicalize_best_effort, host_git_output, NoopScrubber, SandboxRunner};
use thiserror::Error;

use crate::config::{dedup_paths, find_executable};

/// The packaging script of the repository, from the repository root.
pub const PACKAGE_SCRIPT: &str = "apps/bs-desktop/scripts/package-macos.sh";
/// File name of the app bundle that the packaging script makes.
pub const APP_BUNDLE_NAME: &str = "Bot Swarm.app";
/// Environment variable that selects the cargo profile of self-update builds (`debug` or
/// `release`). Debug is the default: it builds much faster.
pub const PROFILE_ENV: &str = "BOT_SWARM_SELF_UPDATE_PROFILE";

/// Longest time for one dependency fetch step.
const FETCH_TIMEOUT: Duration = Duration::from_secs(20 * 60);
/// Longest time for the build.
const BUILD_TIMEOUT: Duration = Duration::from_secs(60 * 60);
/// Longest time for the sandbox tests.
const GUARD_TEST_TIMEOUT: Duration = Duration::from_secs(60 * 60);

/// Why a build did not produce an app.
#[derive(Debug, Error)]
pub enum BuildError {
    /// Core could not prepare the build (not the fault of the commit).
    #[error("{0}")]
    Setup(String),
    /// A step of the build failed. The build log has the details.
    #[error("{step} failed: {message}")]
    Step { step: String, message: String },
}

fn setup(message: impl Into<String>) -> BuildError {
    BuildError::Setup(message.into())
}

/// Cargo profile of a build.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildProfile {
    Debug,
    Release,
}

impl BuildProfile {
    /// The profile from [`PROFILE_ENV`] (debug when unset or unknown).
    pub fn from_env() -> Self {
        match std::env::var(PROFILE_ENV).ok().as_deref().map(str::trim) {
            Some("release") => Self::Release,
            _ => Self::Debug,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Release => "release",
        }
    }
}

/// What a build needs from the machine.
#[derive(Clone)]
pub struct BuildEnv {
    /// Bot Swarm home (`~/.bot-swarm`).
    pub bot_swarm_home: PathBuf,
    /// The user's home.
    pub user_home: PathBuf,
    /// Where to look for `cargo`, `node` and `npm`.
    pub search_path: Vec<PathBuf>,
    /// The kernel sandbox.
    pub sandbox: Arc<dyn SandboxRunner>,
}

/// The folders of the build area.
#[derive(Debug, Clone)]
pub struct BuildArea {
    root: PathBuf,
}

impl BuildArea {
    /// The build area of the Bot Swarm home `home`.
    pub fn new(home: &Path) -> Self {
        Self {
            root: canonicalize_best_effort(home).join("self-dev"),
        }
    }

    /// `<home>/self-dev`.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Request records.
    pub fn requests(&self) -> PathBuf {
        self.root.join("requests")
    }

    /// State made by approved builds.
    pub fn trusted(&self) -> PathBuf {
        self.root.join("trusted")
    }

    /// State of the build that runs or waits for approval.
    pub fn work(&self) -> PathBuf {
        self.root.join("work")
    }

    /// The source checkout of the work area.
    pub fn work_src(&self) -> PathBuf {
        self.work().join("src")
    }

    /// Where the packaging script puts the app bundle.
    pub fn work_out(&self) -> PathBuf {
        self.work().join("out")
    }

    /// The build log of the work area.
    pub fn work_log(&self) -> PathBuf {
        self.work().join("build.log")
    }
}

/// A finished build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildOutcome {
    /// The app bundle, in the work area.
    pub app_path: PathBuf,
    /// Build ID embedded in the app.
    pub build_id: String,
    /// How long the build took.
    pub seconds: u64,
}

/// Deletes `path` and everything in it. A missing path is not an error.
pub async fn remove_tree(path: &Path) -> std::io::Result<()> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || match std::fs::remove_dir_all(&path) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    })
    .await
    .map_err(std::io::Error::other)?
}

/// Copies folder `from` to the new path `to`. On APFS the copy shares the file data
/// (copy-on-write), so it is fast and takes no space until a file changes.
pub async fn clone_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    let (from, to) = (from.to_path_buf(), to.to_path_buf());
    tokio::task::spawn_blocking(move || {
        if clonefile(&from, &to).is_ok() {
            return Ok(());
        }
        // Not APFS, or another volume: a plain copy (on macOS `-c` still clones where it can).
        let flags = if cfg!(target_os = "macos") {
            "-cR"
        } else {
            "-R"
        };
        let status = std::process::Command::new("/bin/cp")
            .arg(flags)
            .arg(&from)
            .arg(&to)
            .status()?;
        if status.success() {
            Ok(())
        } else {
            Err(std::io::Error::other(format!(
                "could not copy `{}` to `{}`",
                from.display(),
                to.display()
            )))
        }
    })
    .await
    .map_err(std::io::Error::other)?
}

#[cfg(target_os = "macos")]
fn clonefile(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let from = std::ffi::CString::new(from.as_os_str().as_bytes())?;
    let to = std::ffi::CString::new(to.as_os_str().as_bytes())?;
    // SAFETY: both pointers are valid NUL-terminated strings for the duration of the call.
    let rc = unsafe { libc::clonefile(from.as_ptr(), to.as_ptr(), 0) };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(not(target_os = "macos"))]
fn clonefile(_from: &Path, _to: &Path) -> std::io::Result<()> {
    Err(std::io::Error::other("clonefile is a macOS call"))
}

/// Makes the work area: a clone of the trusted area, or an empty folder for the first build.
pub async fn reset_work(area: &BuildArea) -> Result<(), BuildError> {
    let work = area.work();
    remove_tree(&work)
        .await
        .map_err(|e| setup(format!("could not clear the build area: {e}")))?;
    std::fs::create_dir_all(area.root())
        .map_err(|e| setup(format!("could not create the build area: {e}")))?;
    let trusted = area.trusted();
    if trusted.is_dir() {
        clone_tree(&trusted, &work)
            .await
            .map_err(|e| setup(format!("could not clone the trusted build area: {e}")))?;
    }
    for dir in ["src", "home", "tmp", "cargo-home", "npm-cache"] {
        std::fs::create_dir_all(work.join(dir))
            .map_err(|e| setup(format!("could not create the build area: {e}")))?;
    }
    // Output of an earlier build is never reused.
    for stale in [area.work_out(), area.work_log()] {
        if stale.is_dir() {
            remove_tree(&stale)
                .await
                .map_err(|e| setup(format!("could not clear the build output: {e}")))?;
        } else {
            let _ = std::fs::remove_file(&stale);
        }
    }
    Ok(())
}

/// Runs hardened host git in `dir` and returns its trimmed stdout.
pub(crate) async fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let output = host_git_output(Path::new("git"), dir, args)
        .await
        .map_err(|e| e.to_string())?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        Err(format!(
            "git {} failed: {}",
            args.first().copied().unwrap_or_default(),
            stderr.trim()
        ))
    }
}

/// Puts commit `sha` of repository `repo` into the source checkout of the work area.
///
/// Only files that differ from the last build change, so cargo rebuilds only what changed.
pub async fn sync_source(area: &BuildArea, repo: &Path, sha: &str) -> Result<(), BuildError> {
    let src = area.work_src();
    if !src.join(".git").exists() {
        git(&src, &["init", "--quiet"]).await.map_err(setup)?;
    }
    let repo_arg = repo.to_string_lossy().into_owned();
    git(
        &src,
        &["fetch", "--quiet", "--no-tags", "--force", &repo_arg, sha],
    )
    .await
    .map_err(setup)?;
    git(&src, &["checkout", "--quiet", "--detach", "--force", sha])
        .await
        .map_err(setup)?;
    let head = git(&src, &["rev-parse", "HEAD"]).await.map_err(setup)?;
    if head != sha {
        return Err(setup(format!(
            "the build area holds commit {head}, not {sha}"
        )));
    }
    // Remove everything the commit does not have, except the build caches.
    git(
        &src,
        &["clean", "-fdxq", "-e", "/target", "-e", "node_modules"],
    )
    .await
    .map_err(setup)?;
    if !src.join(PACKAGE_SCRIPT).is_file() {
        return Err(setup(format!(
            "commit {sha} has no `{PACKAGE_SCRIPT}`: it is not a Bot Swarm commit"
        )));
    }
    Ok(())
}

/// The version of the workspace in the source checkout (`[workspace.package] version`).
pub fn workspace_version(src: &Path) -> Result<String, BuildError> {
    let text = std::fs::read_to_string(src.join("Cargo.toml"))
        .map_err(|e| setup(format!("could not read Cargo.toml of the commit: {e}")))?;
    let doc: toml::Value = toml::from_str(&text)
        .map_err(|e| setup(format!("Cargo.toml of the commit is not valid: {e}")))?;
    let version = doc
        .get("workspace")
        .and_then(|w| w.get("package"))
        .and_then(|p| p.get("version"))
        .and_then(toml::Value::as_str)
        .unwrap_or("0.0.0");
    // The version becomes part of a folder name.
    let ok = !version.is_empty()
        && version.len() <= 32
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.');
    if ok {
        Ok(version.to_owned())
    } else {
        Err(setup(format!(
            "the workspace version `{version}` cannot be part of a build ID"
        )))
    }
}

/// Build ID for commit `sha` (`<version>+<short sha>[-debug]-<UTC time>`, the form that
/// `./run.sh` uses).
pub fn make_build_id(version: &str, sha: &str, profile: BuildProfile) -> String {
    let short: String = sha.chars().take(7).collect();
    let debug = if profile == BuildProfile::Debug {
        "-debug"
    } else {
        ""
    };
    let time = chrono::Utc::now().format("%Y%m%dT%H%M%SZ");
    format!("{version}+{short}{debug}-{time}")
}

/// The commit (short hash) that a build ID names, and whether the build had uncommitted
/// changes. `None` when the ID has another form.
pub fn build_id_commit(build_id: &str) -> Option<(String, bool)> {
    let (_, meta) = build_id.split_once('+')?;
    let mut parts = meta.split('-');
    let sha = parts.next()?;
    let is_hash = (7..=40).contains(&sha.len()) && sha.bytes().all(|b| b.is_ascii_hexdigit());
    is_hash.then(|| (sha.to_owned(), parts.any(|part| part == "dirty")))
}

/// The toolchain of this machine, as the build sandbox sees it.
#[derive(Debug, Clone, Default)]
struct Toolchain {
    /// `PATH` entries, most specific first.
    path: Vec<PathBuf>,
    /// Folders the build may read.
    readable: Vec<PathBuf>,
    /// Environment of the build.
    env: HashMap<String, String>,
}

fn path_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// The real folder of executable `binary`, after its symbolic links.
fn real_dir(binary: &Path) -> Option<PathBuf> {
    canonicalize_best_effort(binary)
        .parent()
        .map(Path::to_path_buf)
}

/// Longest time for one `--version` probe of a host program.
const PROBE_TIMEOUT: Duration = Duration::from_secs(20);

/// Every executable named `name` in `search`, in order.
fn candidates(name: &str, search: &[PathBuf]) -> Vec<PathBuf> {
    search
        .iter()
        .filter_map(|dir| find_executable(name, std::slice::from_ref(dir)))
        .collect()
}

/// Runs `<binary> --version` with an empty environment. `Err` holds why it does not run.
///
/// A host can have more than one copy of a program, and a copy can be broken (for example a
/// Homebrew `node` after one of its libraries was upgraded). The probe runs a program of the
/// host from the fixed search path, never a file of the commit.
async fn probe(binary: &Path) -> Result<(), String> {
    let mut command = tokio::process::Command::new(binary);
    command
        .arg("--version")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .current_dir("/")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let output = match tokio::time::timeout(PROBE_TIMEOUT, command.output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(err)) => return Err(format!("it does not start: {err}")),
        Err(_) => return Err("`--version` did not return".to_owned()),
    };
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let first = stderr.lines().find(|line| !line.trim().is_empty());
    Err(match first {
        Some(line) => format!("{} ({})", line.trim(), output.status),
        None => output.status.to_string(),
    })
}

/// The first `name` in `search` that runs. The error names every copy and why it failed.
async fn working_binary(name: &str, search: &[PathBuf]) -> Result<PathBuf, BuildError> {
    let found = candidates(name, search);
    if found.is_empty() {
        return Err(setup(format!("`{name}` is not installed on this machine")));
    }
    let mut broken = Vec::new();
    for binary in found {
        match probe(&binary).await {
            Ok(()) => return Ok(binary),
            Err(reason) => broken.push(format!("{}: {reason}", binary.display())),
        }
    }
    Err(setup(format!(
        "`{name}` is installed on this machine but does not run. Repair it, then ask for the \
         self-update again. {}",
        broken.join("; ")
    )))
}

impl Toolchain {
    async fn detect(env: &BuildEnv) -> Result<Self, BuildError> {
        let home = &env.user_home;
        let mut search = env.search_path.clone();
        search.extend([
            home.join(".cargo/bin"),
            home.join(".local/share/fnm/aliases/default/bin"),
            home.join(".volta/bin"),
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
        ]);
        let search = dedup_paths(search);
        let mut tc = Self::default();
        let add_binary = |tc: &mut Self, binary: &Path| {
            for dir in [binary.parent().map(Path::to_path_buf), real_dir(binary)]
                .into_iter()
                .flatten()
            {
                tc.readable.push(canonicalize_best_effort(&dir));
            }
            if let Some(dir) = binary.parent() {
                tc.path.push(dir.to_path_buf());
            }
        };
        let find = |name: &str| {
            find_executable(name, &search)
                .ok_or_else(|| setup(format!("`{name}` is not installed on this machine")))
        };
        add_binary(&mut tc, &find("cargo")?);
        add_binary(&mut tc, &find("rustc")?);
        // The first `node` that runs, and the `npm` that belongs to it.
        let node = working_binary("node", &search).await?;
        add_binary(&mut tc, &node);
        let npm = match node.parent().map(|dir| dir.join("npm")) {
            Some(beside) if beside.is_file() => beside,
            _ => find("npm")?,
        };
        add_binary(&mut tc, &npm);
        // `npm` is a script link into `<prefix>/lib/node_modules/npm`.
        if let Some(package) = real_dir(&npm).and_then(|bin| bin.parent().map(Path::to_path_buf)) {
            if package.file_name().is_some_and(|name| name == "npm") {
                tc.readable.push(package);
            }
        }

        // Rustup's toolchains. The build has its own `HOME`, so the variable must name them.
        let rustup = std::env::var_os("RUSTUP_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
            .unwrap_or_else(|| home.join(".rustup"));
        if rustup.is_dir() {
            let rustup = canonicalize_best_effort(&rustup);
            tc.env
                .insert("RUSTUP_HOME".to_owned(), path_string(&rustup));
            tc.readable.push(rustup);
        }

        // The Apple toolchain (linker, SDK).
        let host = bs_security::SystemExtensionHost::default();
        if let Some(developer) = bs_security::ExtensionHost::developer_dir(&host) {
            let sdk = [
                developer.join("SDKs/MacOSX.sdk"),
                developer.join("Platforms/MacOSX.platform/Developer/SDKs/MacOSX.sdk"),
            ]
            .into_iter()
            .find(|sdk| sdk.is_dir());
            if let Some(sdk) = sdk {
                tc.env.insert(
                    "SDKROOT".to_owned(),
                    path_string(&canonicalize_best_effort(&sdk)),
                );
            }
            tc.env
                .insert("DEVELOPER_DIR".to_owned(), path_string(&developer));
            tc.path.push(developer.join("usr/bin"));
            tc.readable.push(developer);
        }
        for dir in ["/usr/bin", "/bin", "/usr/sbin", "/sbin"] {
            tc.path.push(PathBuf::from(dir));
        }
        tc.path = dedup_paths(std::mem::take(&mut tc.path));
        tc.readable = dedup_paths(std::mem::take(&mut tc.readable));
        Ok(tc)
    }
}

/// The sandbox of every build step.
fn sandbox_spec(
    env: &BuildEnv,
    area: &BuildArea,
    toolchain: &Toolchain,
) -> bs_sandbox::SandboxSpec {
    let work = area.work();
    let src = area.work_src();
    let mut spec = bs_sandbox::SandboxSpec::new(src.clone());
    spec.clear_env = true;
    spec.allow_network = false;
    spec.writable_paths = vec![work.clone()];
    // The checkout's git data stays as Core wrote it: the next build runs git there.
    spec.write_denied_paths = vec![src.join(".git")];
    spec.readable_paths = toolchain.readable.clone();
    // Belt and braces: the profile opens nothing else, and these stay closed even if a grant
    // above should ever contain one of them.
    spec.denied_paths = [".ssh", ".aws", ".gnupg", ".config/gh", ".npmrc"]
        .into_iter()
        .map(|rel| env.user_home.join(rel))
        .chain(
            ["vault", "state.db", "bots", "packages", "projects"]
                .into_iter()
                .map(|rel| canonicalize_best_effort(&env.bot_swarm_home).join(rel)),
        )
        .collect();

    let mut vars = toolchain.env.clone();
    if let Ok(path) = std::env::join_paths(&toolchain.path) {
        vars.insert("PATH".to_owned(), path.to_string_lossy().into_owned());
    }
    let dir = |name: &str| path_string(&work.join(name));
    vars.insert("HOME".to_owned(), dir("home"));
    vars.insert("TMPDIR".to_owned(), dir("tmp"));
    vars.insert("CARGO_HOME".to_owned(), dir("cargo-home"));
    vars.insert("npm_config_cache".to_owned(), dir("npm-cache"));
    vars.insert("BS_BUILD_LOG".to_owned(), path_string(&area.work_log()));
    for (name, value) in [
        ("CARGO_TERM_COLOR", "never"),
        ("BS_CARGO_OFFLINE", "1"),
        ("RUSTUP_AUTO_INSTALL", "0"),
        ("npm_config_audit", "false"),
        ("npm_config_fund", "false"),
        ("npm_config_update_notifier", "false"),
        ("NO_COLOR", "1"),
        ("LANG", "en_US.UTF-8"),
    ] {
        vars.insert(name.to_owned(), value.to_owned());
    }
    spec.env = vars;
    spec
}

/// Shell wrapper of a build step: sends all output to the build log, then runs the step.
const STEP_WRAPPER: &str = r#"exec >>"$BS_BUILD_LOG" 2>&1; echo "== step: $BS_STEP"; exec "$@""#;

/// Runs one step in the build sandbox. Its output goes to the build log.
async fn run_step(
    env: &BuildEnv,
    spec: &bs_sandbox::SandboxSpec,
    step: &str,
    argv: &[&str],
    timeout: Duration,
) -> Result<(), BuildError> {
    let mut spec = spec.clone();
    spec.env.insert("BS_STEP".to_owned(), step.to_owned());
    let mut args: Vec<String> = vec!["-c".to_owned(), STEP_WRAPPER.to_owned(), "bs-build".into()];
    args.extend(argv.iter().map(|arg| (*arg).to_owned()));
    let fail = |message: String| BuildError::Step {
        step: step.to_owned(),
        message,
    };
    let mut child = env
        .sandbox
        .spawn(&spec, Path::new("/bin/bash"), &args, Arc::new(NoopScrubber))
        .await
        .map_err(|e| fail(format!("the sandbox did not start: {e}")))?;
    match tokio::time::timeout(timeout, child.wait()).await {
        Ok(Ok(status)) if status.success() => Ok(()),
        Ok(Ok(status)) => Err(fail(format!("it ended with {status}"))),
        Ok(Err(e)) => Err(fail(format!("could not wait for it: {e}"))),
        Err(_) => {
            // Dropping the handle kills the whole process group.
            drop(child);
            Err(fail(format!(
                "it ran longer than {} minutes and was stopped",
                timeout.as_secs() / 60
            )))
        }
    }
}

/// Runs a dependency fetch step: offline first, and with the network only when the offline
/// run fails and `may_go_online` holds.
///
/// A fetch step runs the host's `cargo` or `npm` and no code from the commit, so the network
/// is safe there. It downloads only what a lock file pins by checksum.
async fn fetch_step(
    env: &BuildEnv,
    spec: &bs_sandbox::SandboxSpec,
    step: &str,
    argv: &[&str],
    may_go_online: Result<(), &str>,
) -> Result<(), BuildError> {
    let mut offline: Vec<&str> = argv.to_vec();
    offline.push("--offline");
    let first = run_step(
        env,
        spec,
        &format!("{step} (offline)"),
        &offline,
        FETCH_TIMEOUT,
    )
    .await;
    let Err(BuildError::Step { message, .. }) = first else {
        return first;
    };
    if let Err(why) = may_go_online {
        return Err(BuildError::Step {
            step: step.to_owned(),
            message: format!(
                "{message}. A package is not in the build cache, and Core does not give this \
                 step the network because {why}"
            ),
        });
    }
    let mut online = spec.clone();
    online.allow_network = true;
    run_step(
        env,
        &online,
        &format!("{step} (network)"),
        argv,
        FETCH_TIMEOUT,
    )
    .await
}

/// The target triple of this machine, for `cargo fetch --target`.
fn host_triple() -> String {
    let system = if cfg!(target_os = "macos") {
        "apple-darwin"
    } else {
        "unknown-linux-gnu"
    };
    format!("{}-{system}", std::env::consts::ARCH)
}

/// Fills the cargo registry of the build area with the crates that `Cargo.lock` names.
async fn fetch_crates(
    env: &BuildEnv,
    area: &BuildArea,
    spec: &bs_sandbox::SandboxSpec,
) -> Result<(), BuildError> {
    // Cargo configuration of the commit can name a program to run (a credential provider).
    let may_go_online = if area.work_src().join(".cargo").exists() {
        Err("the commit has its own cargo configuration (`.cargo/`)")
    } else {
        Ok(())
    };
    let target = host_triple();
    fetch_step(
        env,
        spec,
        "cargo fetch",
        &["cargo", "fetch", "--locked", "--target", &target],
        may_go_online,
    )
    .await
}

/// Installs the Node packages that `package-lock.json` names, when the lock file changed
/// since the last install. Package install scripts do not run.
async fn fetch_node_modules(
    env: &BuildEnv,
    area: &BuildArea,
    spec: &bs_sandbox::SandboxSpec,
) -> Result<(), BuildError> {
    let src = area.work_src();
    let lock = std::fs::read(src.join("package-lock.json"))
        .map_err(|e| setup(format!("the commit has no package-lock.json: {e}")))?;
    let stamp = area.work().join("package-lock.installed");
    let fresh = src.join("node_modules").is_dir()
        && std::fs::read(&stamp).is_ok_and(|installed| installed == lock);
    if fresh {
        return Ok(());
    }
    let _ = std::fs::remove_file(&stamp);
    // npm configuration of the commit can name programs and other registries.
    let may_go_online = if src.join(".npmrc").exists() {
        Err("the commit has its own npm configuration (`.npmrc`)")
    } else {
        Ok(())
    };
    fetch_step(
        env,
        spec,
        "npm ci",
        &["npm", "ci", "--ignore-scripts", "--no-audit", "--no-fund"],
        may_go_online,
    )
    .await?;
    std::fs::write(&stamp, &lock)
        .map_err(|e| setup(format!("could not record the installed lock file: {e}")))?;
    Ok(())
}

/// Builds commit `sha` of `repo` in the sandbox and returns the app bundle.
///
/// The caller owns the work area: it calls [`reset_work`] before, and promotes or deletes the
/// area after.
pub async fn build(
    env: &BuildEnv,
    area: &BuildArea,
    repo: &Path,
    sha: &str,
    profile: BuildProfile,
) -> Result<BuildOutcome, BuildError> {
    let started = Instant::now();
    sync_source(area, repo, sha).await?;
    let src = area.work_src();
    let build_id = make_build_id(&workspace_version(&src)?, sha, profile);

    let toolchain = Toolchain::detect(env).await?;
    let spec = sandbox_spec(env, area, &toolchain);
    let gaps = env.sandbox.capabilities().gaps(&spec);
    if !gaps.is_empty() {
        return Err(setup(format!(
            "the sandbox of this machine cannot run the build safely: {}",
            gaps.join("; ")
        )));
    }

    fetch_crates(env, area, &spec).await?;
    fetch_node_modules(env, area, &spec).await?;

    let out = area.work_out();
    let out_arg = path_string(&out);
    run_step(
        env,
        &spec,
        "build",
        &[
            "/bin/bash",
            PACKAGE_SCRIPT,
            "--out",
            &out_arg,
            "--profile",
            profile.as_str(),
            "--build-id",
            &build_id,
            "--quiet",
        ],
        BUILD_TIMEOUT,
    )
    .await?;

    let app_path = out.join(APP_BUNDLE_NAME);
    let binary = app_path.join("Contents/MacOS/bot-swarm");
    if !binary.is_file() {
        return Err(BuildError::Step {
            step: "build".to_owned(),
            message: "the packaging script made no app bundle".to_owned(),
        });
    }
    Ok(BuildOutcome {
        app_path,
        build_id,
        seconds: started.elapsed().as_secs(),
    })
}

/// Runs the tests of the sandbox crates of the work checkout, **outside** the build sandbox.
///
/// A kernel sandbox cannot start inside another one, so these tests skip their live checks in
/// the build. Core runs them for real here, only after the user approved the commit, and
/// before the build is installed. A failure stops the install.
pub async fn run_sandbox_guard_tests(env: &BuildEnv, area: &BuildArea) -> Result<(), BuildError> {
    let toolchain = Toolchain::detect(env).await?;
    let spec = sandbox_spec(env, area, &toolchain);
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(area.work_log())
        .map_err(|e| setup(format!("could not open the build log: {e}")))?;
    let log_err = log
        .try_clone()
        .map_err(|e| setup(format!("could not open the build log: {e}")))?;
    let fail = |message: String| BuildError::Step {
        step: "sandbox tests".to_owned(),
        message,
    };
    let mut child = tokio::process::Command::new("cargo")
        .args(["test", "--offline", "-p", "bs-sandbox", "-p", "bs-security"])
        .current_dir(area.work_src())
        .env_clear()
        .envs(&spec.env)
        .stdin(std::process::Stdio::null())
        .stdout(log)
        .stderr(log_err)
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| fail(format!("cargo did not start: {e}")))?;
    match tokio::time::timeout(GUARD_TEST_TIMEOUT, child.wait()).await {
        Ok(Ok(status)) if status.success() => Ok(()),
        Ok(Ok(status)) => Err(fail(format!("cargo test ended with {status}"))),
        Ok(Err(e)) => Err(fail(format!("could not wait for cargo test: {e}"))),
        Err(_) => Err(fail("the tests ran too long and were stopped".to_owned())),
    }
}

/// Makes the work area the trusted area. Call only for a build that the user approved.
pub async fn promote_work(area: &BuildArea) -> std::io::Result<()> {
    let (work, trusted) = (area.work(), area.trusted());
    // The installed bundle was moved out; drop what is left of the output.
    remove_tree(&area.work_out()).await?;
    remove_tree(&trusted).await?;
    std::fs::rename(&work, &trusted)
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn build_ids_have_the_run_sh_form() {
        let id = make_build_id("0.1.0", &"abcdef0123".repeat(4), BuildProfile::Debug);
        assert!(id.starts_with("0.1.0+abcdef0-debug-"), "{id}");
        assert_eq!(build_id_commit(&id), Some(("abcdef0".to_owned(), false)));
        let release = make_build_id("0.1.0", &"abcdef0123".repeat(4), BuildProfile::Release);
        assert!(!release.contains("debug"));

        assert_eq!(
            build_id_commit("0.1.0+1e320a2-dirty-debug-20261204T081916Z"),
            Some(("1e320a2".to_owned(), true))
        );
        assert_eq!(build_id_commit("0.1.0+nogit-20261204T081916Z"), None);
        assert_eq!(build_id_commit("dev"), None);
    }

    /// Writes an executable `node` script into `dir`.
    fn fake_node(dir: &Path, script: &str) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(dir).expect("dir");
        let path = dir.join("node");
        std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).expect("write");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    #[tokio::test]
    async fn a_broken_copy_of_a_program_is_skipped() {
        let tmp = TempDir::new().expect("temp dir");
        let broken = tmp.path().join("broken");
        let good = tmp.path().join("good");
        fake_node(
            &broken,
            "echo 'dyld: Library not loaded: libada.3.dylib' >&2; exit 134",
        );
        fake_node(&good, "echo v26.3.1");
        let search = vec![broken.clone(), tmp.path().join("missing"), good.clone()];

        let found = working_binary("node", &search).await.expect("node");
        assert_eq!(found, good.join("node"));

        // No copy runs: the error is a setup error that names the copy and the reason.
        let err = working_binary("node", &search[..2])
            .await
            .expect_err("no working node");
        assert!(matches!(err, BuildError::Setup(_)), "{err:?}");
        let text = err.to_string();
        assert!(text.contains("does not run"), "{text}");
        assert!(
            text.contains(&broken.join("node").display().to_string()),
            "{text}"
        );
        assert!(text.contains("libada.3.dylib"), "{text}");

        let err = working_binary("node", &search[1..2])
            .await
            .expect_err("no node at all");
        assert!(err.to_string().contains("not installed"), "{err}");
    }

    #[test]
    fn a_version_that_is_not_a_safe_folder_name_is_refused() {
        let tmp = TempDir::new().expect("temp dir");
        let write = |version: &str| {
            std::fs::write(
                tmp.path().join("Cargo.toml"),
                format!("[workspace.package]\nversion = \"{version}\"\n"),
            )
            .expect("write");
        };
        write("0.2.0");
        assert_eq!(workspace_version(tmp.path()).expect("version"), "0.2.0");
        write("../../x");
        assert!(workspace_version(tmp.path()).is_err());
    }

    #[tokio::test]
    async fn the_work_area_is_a_fresh_clone_of_the_trusted_area() {
        let tmp = TempDir::new().expect("temp dir");
        let area = BuildArea::new(tmp.path());
        // First build: no trusted area yet.
        reset_work(&area).await.expect("reset");
        assert!(area.work_src().is_dir());

        // Unapproved state in the work area does not survive a reset.
        std::fs::write(area.work().join("planted"), "x").expect("write");
        std::fs::create_dir_all(area.trusted().join("src")).expect("dir");
        std::fs::write(area.trusted().join("kept"), "trusted").expect("write");
        std::fs::create_dir_all(area.trusted().join("out")).expect("dir");
        reset_work(&area).await.expect("reset");
        assert!(!area.work().join("planted").exists());
        assert_eq!(
            std::fs::read_to_string(area.work().join("kept")).expect("read"),
            "trusted"
        );
        assert!(!area.work_out().exists(), "old output is never reused");

        // A change in the work area does not reach the trusted area.
        std::fs::write(area.work().join("kept"), "changed").expect("write");
        assert_eq!(
            std::fs::read_to_string(area.trusted().join("kept")).expect("read"),
            "trusted"
        );

        // Promotion replaces the trusted area.
        promote_work(&area).await.expect("promote");
        assert!(!area.work().exists());
        assert_eq!(
            std::fs::read_to_string(area.trusted().join("kept")).expect("read"),
            "changed"
        );
    }
}
