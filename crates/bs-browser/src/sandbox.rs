//! OS-level sandbox builder for headless Chromium sibling processes (`Plan 13`).
//!
//! Strictly equal to or narrower than the Bot's own OS sandbox:
//! - macOS: Seatbelt (`/usr/bin/sandbox-exec -p <sbpl>`) with `(deny default)`, no blanket
//!   `user-preference-read` / `mach-task-name` / `FSEvents`, explicit Mach denials for Keychain,
//!   clipboard (`pasteboard.1`), `windowserver.active`, and `launchservicesd`, scoped exec/mmap
//!   limited to system libraries + managed runtime root, TCP loopback-only egress locked strictly
//!   to `127.0.0.1:<proxy_port>`, and filesystem RW limited strictly to this profile's active
//!   user-data, private tmp, and exchange downloads dir.
//! - Linux: Fail-closed `bubblewrap` requiring `--unshare-net` (never runs with open host network).
//! - Fail-closed: refuses to start if the host sandbox wrapper is missing or any path overlaps
//!   the deny list or exposes broad user directories.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use bs_sandbox::canonicalize_best_effort;

use crate::error::{BrowserError, Result};
use crate::netns_bridge::NETNS_PROXY_URL_PLACEHOLDER;
use crate::runtime::{hardened_chromium_args, BrowserRuntime};

/// Concrete outer command (`sandbox-exec` or `bwrap`) wrapping Chromium.
#[derive(Debug, Clone)]
pub struct BrowserSandboxCommand {
    pub executable: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
    /// Generated macOS Seatbelt profile (retained for audit/tests).
    pub generated_sbpl: Option<String>,
}

/// Inputs used to construct a fail-closed OS sandbox for one browser profile instance.
#[derive(Debug, Clone)]
pub struct BrowserSandboxInput {
    pub runtime: BrowserRuntime,
    /// Active browser run directory (`~/.bot-swarm/browsers/active/<profile_id>`).
    pub active_dir: PathBuf,
    /// Writable Chromium `--user-data-dir` inside `active_dir`.
    pub user_data_dir: PathBuf,
    /// Writable synthetic `HOME` and `TMPDIR` inside `active_dir`.
    pub tmp_dir: PathBuf,
    /// Read-only staging directory for Core-mediated uploads.
    pub uploads_dir: PathBuf,
    /// Writable directory for Core-mediated downloads.
    pub downloads_dir: PathBuf,
    /// Loopback TCP port of Core's [`crate::proxy::BrowserEgressProxy`].
    pub proxy_port: u16,
    /// Proxy URL (`http://127.0.0.1:<port>`).
    pub proxy_url: String,
    /// Unix Domain Socket path for Core's [`crate::proxy::BrowserEgressProxy`] (used by Linux
    /// `bwrap --unshare-all` so Chromium runs in a fully isolated network namespace).
    pub proxy_uds_path: Option<PathBuf>,
    /// Explicit core + user deny list (always placed last on macOS, verified non-overlapping on Linux).
    pub denied_paths: Vec<PathBuf>,
}

/// Builds the OS-enforced sandbox invocation for a headless Chromium instance.
pub fn build_browser_sandbox_command(input: &BrowserSandboxInput) -> Result<BrowserSandboxCommand> {
    if input.proxy_port == 0 {
        return Err(BrowserError::Sandbox(
            "browser egress proxy port must be non-zero".to_owned(),
        ));
    }
    validate_paths_against_denies(input)?;

    #[cfg(target_os = "macos")]
    {
        build_macos_seatbelt_command(input)
    }
    #[cfg(target_os = "linux")]
    {
        build_linux_bwrap_command(input)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        Err(BrowserError::Sandbox(
            "OS-sandboxed browser is only supported on macOS and Linux".to_owned(),
        ))
    }
}

fn paths_overlap(a: &Path, b: &Path) -> bool {
    if a == b || a.starts_with(b) || b.starts_with(a) {
        return true;
    }
    #[cfg(target_os = "macos")]
    {
        let a_lower = a.to_string_lossy().to_ascii_lowercase();
        let b_lower = b.to_string_lossy().to_ascii_lowercase();
        if a_lower == b_lower
            || a_lower.starts_with(&format!("{b_lower}/"))
            || b_lower.starts_with(&format!("{a_lower}/"))
        {
            return true;
        }
    }
    false
}

/// Validates that no browser writable/readable root overlaps any denied path or exposes a broad
/// host root such as `$HOME`, `/`, or `/tmp`.
fn validate_paths_against_denies(input: &BrowserSandboxInput) -> Result<()> {
    let active_dir = canonicalize_best_effort(&input.active_dir);
    let user_data_dir = canonicalize_best_effort(&input.user_data_dir);
    let tmp_dir = canonicalize_best_effort(&input.tmp_dir);
    let uploads_dir = canonicalize_best_effort(&input.uploads_dir);
    let downloads_dir = canonicalize_best_effort(&input.downloads_dir);
    let runtime_root = canonicalize_best_effort(&input.runtime.readable_root);

    let denied_canon: Vec<PathBuf> = input
        .denied_paths
        .iter()
        .map(|p| canonicalize_best_effort(p))
        .collect();

    for path in [
        &user_data_dir,
        &tmp_dir,
        &downloads_dir,
        &uploads_dir,
        &active_dir,
    ] {
        if let Some(d) = denied_canon.iter().find(|d| paths_overlap(path, d)) {
            return Err(BrowserError::Sandbox(format!(
                "browser sandbox path `{}` overlaps denied path `{}`",
                path.display(),
                d.display()
            )));
        }
    }

    // Refuse overly broad `runtime_root` that would expose user data or the whole filesystem.
    let mut forbidden_runtime_roots: Vec<PathBuf> = vec![
        canonicalize_best_effort(Path::new("/")),
        canonicalize_best_effort(Path::new("/tmp")),
        canonicalize_best_effort(Path::new("/var")),
        canonicalize_best_effort(Path::new("/Users")),
        canonicalize_best_effort(Path::new("/home")),
    ];
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() {
            let h = canonicalize_best_effort(Path::new(&home));
            forbidden_runtime_roots.push(h.clone());
            forbidden_runtime_roots.push(h.join(".bot-swarm"));
        }
    }
    if forbidden_runtime_roots.contains(&runtime_root) {
        return Err(BrowserError::Sandbox(format!(
            "refusing overly broad browser runtime root `{}`",
            runtime_root.display()
        )));
    }
    if let Some(d) = denied_canon
        .iter()
        .find(|d| paths_overlap(&runtime_root, d))
    {
        return Err(BrowserError::Sandbox(format!(
            "browser runtime root `{}` overlaps denied path `{}`",
            runtime_root.display(),
            d.display()
        )));
    }
    Ok(())
}

/// Generates the macOS Seatbelt SBPL profile for a sandboxed headless Chromium process.
#[cfg(target_os = "macos")]
pub fn generate_browser_seatbelt_profile(input: &BrowserSandboxInput) -> Result<String> {
    if input.proxy_port == 0 {
        return Err(BrowserError::Sandbox(
            "browser egress proxy port must be non-zero".to_owned(),
        ));
    }
    validate_paths_against_denies(input)?;

    let active_dir = canonicalize_best_effort(&input.active_dir);
    let user_data_dir = canonicalize_best_effort(&input.user_data_dir);
    let tmp_dir = canonicalize_best_effort(&input.tmp_dir);
    let uploads_dir = canonicalize_best_effort(&input.uploads_dir);
    let downloads_dir = canonicalize_best_effort(&input.downloads_dir);
    let runtime_root = canonicalize_best_effort(&input.runtime.readable_root);

    let writable_roots = [&user_data_dir, &tmp_dir, &downloads_dir];
    let denied_canon: Vec<PathBuf> = input
        .denied_paths
        .iter()
        .map(|p| canonicalize_best_effort(p))
        .collect();

    let mut lines = vec![
        "(version 1)".to_owned(),
        "(deny default)".to_owned(),
        String::new(),
        ";; Process & IPC strictly within the browser's own sandbox".to_owned(),
        "(allow process-fork)".to_owned(),
        "(allow signal (target same-sandbox))".to_owned(),
        "(allow process-info* (target same-sandbox))".to_owned(),
        "(allow sysctl-read)".to_owned(),
        "(allow ipc-posix-shm*)".to_owned(),
        "(allow file-read-metadata)".to_owned(),
        "(allow mach-register (local-name-prefix \"\"))".to_owned(),
        "(allow mach-register (global-name-prefix \"chrome-headless-shell.MachPortRendezvousServer.\"))".to_owned(),
        "(allow mach-register (global-name-prefix \"headless_shell.MachPortRendezvousServer.\"))".to_owned(),
        "(allow mach-register (global-name-prefix \"org.chromium.Chromium.MachPortRendezvousServer.\"))".to_owned(),
        String::new(),
        ";; Executable mapping & exec restricted ONLY to immutable system libs + managed runtime".to_owned(),
    ];

    for exec_root in [
        "/System",
        "/usr/lib",
        "/Library/Apple",
        "/private/var/db/dyld",
    ] {
        let esc = escape_sbpl(exec_root)?;
        lines.push(format!(
            "(allow process-exec file-map-executable (subpath \"{esc}\"))"
        ));
    }
    let rt_esc = escape_sbpl_path(&runtime_root)?;
    lines.push(format!(
        "(allow process-exec file-map-executable (subpath \"{rt_esc}\"))"
    ));

    lines.extend([
        String::new(),
        ";; Strict Mach service allowlist: local Mojo + chrome-headless-shell rendezvous + minimal system/fonts".to_owned(),
        ";; Never allows com.google.Chrome.* (user's personal Chrome), FSEvents, or user-preference-read.".to_owned(),
        "(allow mach-lookup".to_owned(),
        "  (local-name-prefix \"\")".to_owned(),
        "  (global-name-prefix \"chrome-headless-shell.MachPortRendezvousServer.\")".to_owned(),
        "  (global-name-prefix \"headless_shell.MachPortRendezvousServer.\")".to_owned(),
        "  (global-name-prefix \"org.chromium.Chromium.MachPortRendezvousServer.\")".to_owned(),
        "  (global-name \"com.apple.system.opendirectoryd.libinfo\")".to_owned(),
        "  (global-name \"com.apple.system.opendirectoryd.membership\")".to_owned(),
        "  (global-name \"com.apple.system.notification_center\")".to_owned(),
        "  (global-name \"com.apple.logd\")".to_owned(),
        "  (global-name \"com.apple.system.logger\")".to_owned(),
        "  (global-name \"com.apple.bsd.dirhelper\")".to_owned(),
        "  (global-name \"com.apple.fonts\")".to_owned(),
        "  (global-name \"com.apple.FontObjectsServer\")".to_owned(),
        "  (global-name \"com.apple.CoreServices.coreservicesd\")".to_owned(),
        "  (global-name \"com.apple.PowerManagement.control\")".to_owned(),
        "  (global-name \"com.apple.SystemConfiguration.configd\")".to_owned(),
        ")".to_owned(),
        ";; Explicit Mach denials: no Keychain, no Clipboard, no WindowServer, no LaunchServices, no cfprefsd".to_owned(),
        "(deny mach-lookup".to_owned(),
        "  (global-name \"com.apple.pasteboard.1\")".to_owned(),
        "  (global-name \"com.apple.SecurityServer\")".to_owned(),
        "  (global-name \"com.apple.securityd.xpc\")".to_owned(),
        "  (global-name \"com.apple.security.agent\")".to_owned(),
        "  (global-name \"com.apple.windowserver.active\")".to_owned(),
        "  (global-name \"com.apple.coreservices.launchservicesd\")".to_owned(),
        "  (global-name \"com.apple.cfprefsd.daemon\")".to_owned(),
        "  (global-name \"com.apple.cfprefsd.agent\")".to_owned(),
        "  (global-name \"com.apple.FSEvents\")".to_owned(),
        ")".to_owned(),
        String::new(),
        ";; Read-only system runtime, fonts, and managed chrome-headless-shell bundle".to_owned(),
    ]);

    for sys in [
        "/System",
        "/usr/lib",
        "/usr/share",
        "/Library/Apple",
        "/Library/Fonts",
        "/private/var/db/dyld",
        "/private/var/db/timezone",
        "/private/etc",
    ] {
        lines.push(format!(
            "(allow file-read* (subpath \"{}\"))",
            escape_sbpl(sys)?
        ));
    }
    lines.push(format!("(allow file-read* (subpath \"{rt_esc}\"))"));
    lines.push(format!(
        "(allow file-read* (subpath \"{}\"))",
        escape_sbpl_path(&uploads_dir)?
    ));
    lines.push("(allow file-read-data (literal \"/\"))".to_owned());
    lines.push("(allow file-read* (literal \"/dev/null\") (literal \"/dev/zero\") (literal \"/dev/random\") (literal \"/dev/urandom\") (regex #\"^/dev/fd/\"))".to_owned());
    lines.push("(allow file-write* (literal \"/dev/null\"))".to_owned());
    lines.push(String::new());

    lines.push(";; Writable: ONLY this profile's active user-data, tmp, and downloads".to_owned());
    for w in &writable_roots {
        lines.push(format!(
            "(allow file-read* file-write* (subpath \"{}\"))",
            escape_sbpl_path(w)?
        ));
    }

    // `chrome-headless-shell`'s ProcessSingleton creates an `org.chromium.Chromium.*` socket
    // directory under DARWIN_USER_TEMP_DIR or /private/tmp when user-data-dir exceeds the 103-byte
    // sockaddr_un limit. Never allow `com.google.Chrome.*` (which belongs to personal Chrome.app).
    let mut singleton_prefixes = vec!["/private/tmp".to_owned()];
    if let Some(darwin_tmp) = macos_darwin_user_temp_dir() {
        singleton_prefixes.push(darwin_tmp);
    }
    for prefix in &singleton_prefixes {
        let re_prefix = escape_sbpl_regex_literal(prefix)?;
        lines.push(format!(
            "(allow file-read* file-write* (regex #\"^{re_prefix}/\\.?org\\.chromium\\.Chromium\\.[^/]+(/.*)?$\"))"
        ));
    }
    lines.push(String::new());

    lines.push(
        ";; Network: TCP to Core's localhost BrowserEgressProxy port ONLY (no UDP, no external)"
            .to_owned(),
    );
    lines.push("(deny network*)".to_owned());
    lines.push(format!(
        "(allow network-outbound (remote tcp \"localhost:{}\"))",
        input.proxy_port
    ));
    for dir in [&user_data_dir, &tmp_dir] {
        let esc = escape_sbpl_path(dir)?;
        lines.push(format!(
            "(allow network-bind network-inbound (local unix-socket (subpath \"{esc}\")))"
        ));
        lines.push(format!(
            "(allow network-outbound (remote unix-socket (subpath \"{esc}\")))"
        ));
    }
    for prefix in &singleton_prefixes {
        let re_prefix = escape_sbpl_regex_literal(prefix)?;
        lines.push(format!(
            "(allow network-bind network-inbound (local unix-socket (regex #\"^{re_prefix}/\\.?org\\.chromium\\.Chromium\\.[^/]+(/.*)?$\")))"
        ));
        lines.push(format!(
            "(allow network-outbound (remote unix-socket (regex #\"^{re_prefix}/\\.?org\\.chromium\\.Chromium\\.[^/]+(/.*)?$\")))"
        ));
    }
    lines.push(String::new());

    lines.push(";; Explicit denials (placed last so they always win over every allow)".to_owned());
    let mut denied_set: BTreeSet<PathBuf> = denied_canon.into_iter().collect();
    // Deny user's personal browser profiles, 1Password, Keychain, SSH/cloud creds, and Bot Swarm
    // sensitive trees (vault, state.db, profiles/, bots/, packages/) outside this profile's active_dir.
    if let Ok(home) = std::env::var("HOME") {
        let h = PathBuf::from(home);
        for extra in [
            h.join("Library/Application Support/Google/Chrome"),
            h.join("Library/Application Support/Chromium"),
            h.join("Library/Application Support/Arc"),
            h.join("Library/Application Support/BraveSoftware"),
            h.join("Library/Application Support/Firefox"),
            h.join("Library/Safari"),
            h.join("Library/Group Containers/2BUA8C4S2C.com.1password"),
            h.join("Library/Keychains"),
            h.join("Library/Preferences"),
            h.join(".ssh"),
            h.join(".aws"),
            h.join(".gnupg"),
            h.join(".bot-swarm/vault"),
            h.join(".bot-swarm/bots"),
            h.join(".bot-swarm/packages"),
            h.join(".bot-swarm/browsers/profiles"),
        ] {
            let c = canonicalize_best_effort(&extra);
            if !writable_roots.iter().any(|w| w.starts_with(&c))
                && !uploads_dir.starts_with(&c)
                && !runtime_root.starts_with(&c)
            {
                denied_set.insert(c);
            }
        }
    }
    // Also deny sibling profiles under the parent `active/` directory if `active_dir` is inside one.
    if let Some(active_parent) = active_dir.parent() {
        if let Some(browsers_root) = active_parent.parent() {
            let profiles_sibling = canonicalize_best_effort(&browsers_root.join("profiles"));
            if !writable_roots
                .iter()
                .any(|w| w.starts_with(&profiles_sibling))
            {
                denied_set.insert(profiles_sibling);
            }
        }
        if let Ok(entries) = std::fs::read_dir(active_parent) {
            for entry in entries.flatten() {
                let sibling = canonicalize_best_effort(&entry.path());
                if sibling != active_dir && !writable_roots.iter().any(|w| w.starts_with(&sibling))
                {
                    denied_set.insert(sibling);
                }
            }
        }
    }
    for d in denied_set {
        let esc = escape_sbpl_path(&d)?;
        lines.push(format!(
            "(deny file-read* file-read-metadata file-write* (subpath \"{esc}\"))"
        ));
    }
    // Uploads dir is strictly read-only for the browser.
    lines.push(format!(
        "(deny file-write* (subpath \"{}\"))",
        escape_sbpl_path(&uploads_dir)?
    ));

    Ok(lines.join("\n"))
}

#[cfg(target_os = "macos")]
fn build_macos_seatbelt_command(input: &BrowserSandboxInput) -> Result<BrowserSandboxCommand> {
    let seatbelt = PathBuf::from(bs_sandbox::nono_runner::MACOS_SANDBOX_EXEC_PATH);
    if !seatbelt.is_file() {
        return Err(BrowserError::Sandbox(
            "`/usr/bin/sandbox-exec` not found; refusing to run browser unsandboxed".to_owned(),
        ));
    }
    let sbpl = generate_browser_seatbelt_profile(input)?;
    let user_data_dir = canonicalize_best_effort(&input.user_data_dir);
    let tmp_dir = canonicalize_best_effort(&input.tmp_dir);
    let crashes = tmp_dir.join("crashes");
    let _ = std::fs::create_dir_all(&crashes);

    // macOS forbids nested sandbox_init(), so Chromium runs with `--no-sandbox` inside our
    // strictly tighter outer Seatbelt profile.
    let chrome_args = hardened_chromium_args(
        &user_data_dir,
        &input.proxy_url,
        &crashes,
        input.runtime.is_headless_shell,
        true,
    );
    let mut args = Vec::with_capacity(3 + chrome_args.len());
    args.push("-p".to_owned());
    args.push(sbpl.clone());
    args.push(input.runtime.executable.to_string_lossy().into_owned());
    args.extend(chrome_args);

    let env = vec![
        ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
        ("HOME".to_owned(), tmp_dir.to_string_lossy().into_owned()),
        ("TMPDIR".to_owned(), tmp_dir.to_string_lossy().into_owned()),
        ("LANG".to_owned(), "en_US.UTF-8".to_owned()),
    ];

    Ok(BrowserSandboxCommand {
        executable: seatbelt,
        args,
        cwd: tmp_dir,
        env,
        generated_sbpl: Some(sbpl),
    })
}

/// Generates the Linux `bwrap --unshare-all` argument vector (compiled on all platforms for
/// deterministic security testing).
///
/// Key guarantees:
/// - `--unshare-all` isolates user, pid, ipc, uts, cgroup, AND **network** (`--unshare-net`),
///   preventing any direct internet, host loopback, RFC 1918, cloud metadata, or abstract Unix
///   socket access even with `--no-sandbox`.
/// - Does NOT bind `/etc/resolv.conf` (DNS happens strictly in Core's `BrowserEgressProxy`).
/// - Mounts managed Chromium `policies.json` read-only at `/etc/chromium/policies/managed/` and
///   `/etc/opt/chrome/policies/managed/`.
/// - Mounts ONLY the single `bridge_exe` binary (never its parent dir) and ONLY the single
///   `proxy_uds_path` socket inside `/run/bs-proxy/egress.sock`, running
///   `internal-browser-bridge --uds /run/bs-proxy/egress.sock -- <chrome> <args>`.
pub fn generate_linux_bwrap_args(
    input: &BrowserSandboxInput,
    bridge_exe: &Path,
) -> Result<(Vec<String>, PathBuf)> {
    validate_paths_against_denies(input)?;
    let uds_path = input.proxy_uds_path.as_ref().ok_or_else(|| {
        BrowserError::Sandbox(
            "Linux bwrap --unshare-all requires `proxy_uds_path` for isolated egress bridging"
                .to_owned(),
        )
    })?;
    let active_dir = canonicalize_best_effort(&input.active_dir);
    let user_data_dir = canonicalize_best_effort(&input.user_data_dir);
    let tmp_dir = canonicalize_best_effort(&input.tmp_dir);
    let uploads_dir = canonicalize_best_effort(&input.uploads_dir);
    let downloads_dir = canonicalize_best_effort(&input.downloads_dir);
    let runtime_root = canonicalize_best_effort(&input.runtime.readable_root);
    let bridge_canon = canonicalize_best_effort(bridge_exe);
    let uds_canon = canonicalize_best_effort(uds_path);
    let crashes = tmp_dir.join("crashes");
    let _ = std::fs::create_dir_all(&crashes);

    const IN_SANDBOX_BRIDGE: &str = "/usr/local/bin/bs-browser-bridge";
    const IN_SANDBOX_UDS: &str = "/run/bs-proxy/egress.sock";

    let mut args = vec![
        "--unshare-all".to_owned(),
        "--die-with-parent".to_owned(),
        "--new-session".to_owned(),
        "--proc".to_owned(),
        "/proc".to_owned(),
        "--dev".to_owned(),
        "/dev".to_owned(),
        "--tmpfs".to_owned(),
        "/tmp".to_owned(),
        "--tmpfs".to_owned(),
        "/dev/shm".to_owned(),
        "--tmpfs".to_owned(),
        "/home/bot".to_owned(),
        "--tmpfs".to_owned(),
        "/run/bs-proxy".to_owned(),
    ];

    for ro in ["/usr", "/lib", "/lib64", "/bin", "/etc/ssl", "/etc/fonts"] {
        if Path::new(ro).exists() {
            args.extend(["--ro-bind".to_owned(), ro.to_owned(), ro.to_owned()]);
        }
    }

    // Mount managed Chromium policies read-only where Chromium actually reads them on Linux.
    let policies_file = active_dir.join("policies.json");
    if policies_file.is_file() {
        let p_str = policies_file.to_string_lossy().into_owned();
        args.extend([
            "--dir".to_owned(),
            "/etc/chromium/policies/managed".to_owned(),
            "--ro-bind".to_owned(),
            p_str.clone(),
            "/etc/chromium/policies/managed/bot-swarm.json".to_owned(),
            "--dir".to_owned(),
            "/etc/opt/chrome/policies/managed".to_owned(),
            "--ro-bind".to_owned(),
            p_str,
            "/etc/opt/chrome/policies/managed/bot-swarm.json".to_owned(),
        ]);
    }

    // Read-only: managed browser runtime, uploads staging, and ONLY the bridge binary itself.
    let rt_str = runtime_root.to_string_lossy().into_owned();
    args.extend(["--ro-bind".to_owned(), rt_str.clone(), rt_str]);
    let up_str = uploads_dir.to_string_lossy().into_owned();
    args.extend(["--ro-bind".to_owned(), up_str.clone(), up_str]);
    args.extend([
        "--ro-bind".to_owned(),
        bridge_canon.to_string_lossy().into_owned(),
        IN_SANDBOX_BRIDGE.to_owned(),
    ]);

    // Read-write: ONLY this profile's active user-data, tmp, downloads, and Core's proxy UDS.
    for rw in [&user_data_dir, &tmp_dir, &downloads_dir] {
        let s = rw.to_string_lossy().into_owned();
        args.extend(["--bind".to_owned(), s.clone(), s]);
    }
    args.extend([
        "--bind".to_owned(),
        uds_canon.to_string_lossy().into_owned(),
        IN_SANDBOX_UDS.to_owned(),
    ]);

    args.extend([
        "--".to_owned(),
        IN_SANDBOX_BRIDGE.to_owned(),
        "internal-browser-bridge".to_owned(),
        "--uds".to_owned(),
        IN_SANDBOX_UDS.to_owned(),
        "--".to_owned(),
        input.runtime.executable.to_string_lossy().into_owned(),
    ]);
    args.extend(hardened_chromium_args(
        &user_data_dir,
        NETNS_PROXY_URL_PLACEHOLDER,
        &crashes,
        input.runtime.is_headless_shell,
        true,
    ));

    Ok((args, tmp_dir))
}

#[cfg(target_os = "linux")]
fn build_linux_bwrap_command(input: &BrowserSandboxInput) -> Result<BrowserSandboxCommand> {
    let bwrap = find_binary("bwrap").ok_or_else(|| {
        BrowserError::Sandbox(
            "bubblewrap (`bwrap`) not found on PATH; refusing to run browser unsandboxed"
                .to_owned(),
        )
    })?;
    let bridge_exe = std::env::current_exe().map_err(|e| {
        BrowserError::Sandbox(format!(
            "cannot resolve current executable for Linux netns proxy bridge: {e}"
        ))
    })?;
    let (args, tmp_dir) = generate_linux_bwrap_args(input, &bridge_exe)?;
    let env = vec![
        ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
        ("HOME".to_owned(), "/home/bot".to_owned()),
        ("TMPDIR".to_owned(), tmp_dir.to_string_lossy().into_owned()),
        ("LANG".to_owned(), "en_US.UTF-8".to_owned()),
    ];
    Ok(BrowserSandboxCommand {
        executable: bwrap,
        args,
        cwd: tmp_dir,
        env,
        generated_sbpl: None,
    })
}

#[cfg(target_os = "linux")]
fn find_binary(name: &str) -> Option<PathBuf> {
    for dir in ["/usr/bin", "/bin", "/usr/local/bin"] {
        let cand = Path::new(dir).join(name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let cand = dir.join(name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn macos_darwin_user_temp_dir() -> Option<String> {
    let out = std::process::Command::new("/usr/bin/getconf")
        .arg("DARWIN_USER_TEMP_DIR")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if raw.is_empty() {
        return None;
    }
    let canon = canonicalize_best_effort(Path::new(&raw));
    Some(canon.to_string_lossy().trim_end_matches('/').to_owned())
}

#[cfg(target_os = "macos")]
fn escape_sbpl(raw: &str) -> Result<String> {
    if raw.contains('\0') {
        return Err(BrowserError::Sandbox("NUL byte in sandbox path".to_owned()));
    }
    Ok(raw.replace('\\', "\\\\").replace('"', "\\\""))
}

#[cfg(target_os = "macos")]
fn escape_sbpl_path(path: &Path) -> Result<String> {
    let text = path
        .to_str()
        .ok_or_else(|| BrowserError::Sandbox(format!("non-UTF-8 path: {}", path.display())))?;
    escape_sbpl(text)
}

#[cfg(target_os = "macos")]
fn escape_sbpl_regex_literal(raw: &str) -> Result<String> {
    let mut out = String::with_capacity(raw.len() + 8);
    for ch in raw.chars() {
        if ch == '\0' {
            return Err(BrowserError::Sandbox(
                "NUL byte in sandbox regex".to_owned(),
            ));
        }
        if matches!(
            ch,
            '.' | '^'
                | '$'
                | '*'
                | '+'
                | '?'
                | '('
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | '|'
                | '\\'
                | '"'
        ) {
            out.push('\\');
        }
        out.push(ch);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn sample_input(tmp: &TempDir) -> BrowserSandboxInput {
        let rt_dir = tmp.path().join("runtimes/hs-159");
        let active = tmp.path().join("active/prof_bot_a");
        std::fs::create_dir_all(&rt_dir).expect("rt dir");
        std::fs::create_dir_all(active.join("user-data")).expect("udir");
        std::fs::create_dir_all(active.join("tmp")).expect("tmp");
        std::fs::create_dir_all(active.join("uploads")).expect("up");
        std::fs::create_dir_all(active.join("downloads")).expect("dl");
        std::fs::write(active.join("policies.json"), b"{}").expect("policies");
        let exe = rt_dir.join("chrome-headless-shell");
        std::fs::write(&exe, b"bin").expect("exe");
        BrowserSandboxInput {
            runtime: BrowserRuntime {
                executable: exe,
                readable_root: rt_dir,
                source: "managed".to_owned(),
                version: Some("159.0.0.0".to_owned()),
                is_headless_shell: true,
            },
            active_dir: active.clone(),
            user_data_dir: active.join("user-data"),
            tmp_dir: active.join("tmp"),
            uploads_dir: active.join("uploads"),
            downloads_dir: active.join("downloads"),
            proxy_port: 43210,
            proxy_url: "http://127.0.0.1:43210".to_owned(),
            proxy_uds_path: Some(active.join("proxy.sock")),
            denied_paths: vec![tmp.path().join("denied")],
        }
    }

    #[test]
    fn linux_bwrap_uses_unshare_all_netns_bridge_managed_policies_and_no_resolv_conf(
    ) -> anyhow::Result<()> {
        let tmp = TempDir::new()?;
        let input = sample_input(&tmp);
        let bridge = tmp.path().join("bot-swarm-daemon");
        std::fs::write(&bridge, b"elf")?;

        let (args, _tmp_dir) = generate_linux_bwrap_args(&input, &bridge)?;

        assert!(args.contains(&"--unshare-all".to_owned()));
        assert!(args.contains(&"--die-with-parent".to_owned()));
        assert!(args.contains(&"--new-session".to_owned()));
        // Must NEVER expose host DNS config into the isolated netns.
        assert!(!args.iter().any(|a| a.contains("resolv.conf")));
        // Managed Chromium policies mounted where Chromium reads them on Linux.
        assert!(args.contains(&"/etc/chromium/policies/managed/bot-swarm.json".to_owned()));
        assert!(args.contains(&"/etc/opt/chrome/policies/managed/bot-swarm.json".to_owned()));
        // Proxy UDS socket + internal-browser-bridge + placeholder wired cleanly.
        assert!(args.contains(&"/run/bs-proxy/egress.sock".to_owned()));
        assert!(args.contains(&"internal-browser-bridge".to_owned()));
        assert!(args
            .iter()
            .any(|a| a == &format!("--proxy-server={NETNS_PROXY_URL_PLACEHOLDER}")));
        Ok(())
    }

    #[test]
    fn linux_bwrap_rejects_missing_uds_denied_overlap_and_broad_runtime_root() -> anyhow::Result<()>
    {
        let tmp = TempDir::new()?;
        let bridge = tmp.path().join("bot-swarm-daemon");
        std::fs::write(&bridge, b"elf")?;

        // 1. Missing proxy_uds_path -> fail closed.
        let mut no_uds = sample_input(&tmp);
        no_uds.proxy_uds_path = None;
        assert!(generate_linux_bwrap_args(&no_uds, &bridge).is_err());

        // 2. Denied path overlapping writable dir -> fail closed.
        let mut overlap = sample_input(&tmp);
        overlap.denied_paths.push(overlap.downloads_dir.clone());
        assert!(generate_linux_bwrap_args(&overlap, &bridge).is_err());

        // 3. Broad runtime root (`/tmp` or `$HOME`) -> fail closed.
        let mut broad = sample_input(&tmp);
        broad.runtime.readable_root = PathBuf::from("/tmp");
        assert!(generate_linux_bwrap_args(&broad, &bridge).is_err());
        Ok(())
    }

    #[test]
    fn default_browser_denies_allow_managed_runtime_and_active_profile_while_user_deny_blocks(
    ) -> anyhow::Result<()> {
        let tmp = TempDir::new()?;
        let home = tmp.path().join("home");
        let bs_home = home.join(".bot-swarm");
        let browsers = bs_home.join("browsers");
        let rt_dir = browsers.join("runtimes/chrome-headless-shell-159");
        let active = browsers.join("active/prof_bot_main");
        let sibling = browsers.join("active/prof_bot_other");
        std::fs::create_dir_all(&rt_dir)?;
        std::fs::create_dir_all(active.join("user-data"))?;
        std::fs::create_dir_all(active.join("tmp"))?;
        std::fs::create_dir_all(active.join("exchange/uploads"))?;
        std::fs::create_dir_all(active.join("exchange/downloads"))?;
        std::fs::create_dir_all(&sibling)?;
        std::fs::write(active.join("policies.json"), b"{}")?;
        let exe = rt_dir.join("chrome-headless-shell");
        std::fs::write(&exe, b"bin")?;

        let mut input = BrowserSandboxInput {
            runtime: BrowserRuntime {
                executable: exe,
                readable_root: rt_dir,
                source: "managed".to_owned(),
                version: Some("159.0.0.0".to_owned()),
                is_headless_shell: true,
            },
            active_dir: active.clone(),
            user_data_dir: active.join("user-data"),
            tmp_dir: active.join("tmp"),
            uploads_dir: active.join("exchange/uploads"),
            downloads_dir: active.join("exchange/downloads"),
            proxy_port: 43210,
            proxy_url: "http://127.0.0.1:43210".to_owned(),
            proxy_uds_path: Some(active.join("proxy.sock")),
            denied_paths: bs_sandbox::SandboxSpec::default_browser_denied_paths(
                Some(&home),
                &bs_home,
            ),
        };

        let bridge = tmp.path().join("bot-swarm-daemon");
        std::fs::write(&bridge, b"elf")?;
        assert!(generate_linux_bwrap_args(&input, &bridge).is_ok());

        #[cfg(target_os = "macos")]
        {
            let sbpl = generate_browser_seatbelt_profile(&input)?;
            let canon_profiles = canonicalize_best_effort(&browsers.join("profiles"));
            let canon_sibling = canonicalize_best_effort(&sibling);
            let canon_vault = canonicalize_best_effort(&bs_home.join("vault"));
            assert!(sbpl.contains(&canon_profiles.to_string_lossy().into_owned()));
            assert!(sbpl.contains(&canon_sibling.to_string_lossy().into_owned()));
            assert!(sbpl.contains(&canon_vault.to_string_lossy().into_owned()));
        }

        // Adding a conflicting user denial for `browsers/` must still fail closed.
        input.denied_paths.push(browsers.clone());
        let err = generate_linux_bwrap_args(&input, &bridge)
            .expect_err("explicit user deny on browsers/ must block launch");
        assert!(err.to_string().contains("overlaps denied path"), "{err}");

        #[cfg(target_os = "macos")]
        {
            let err = generate_browser_seatbelt_profile(&input)
                .expect_err("explicit user deny on browsers/ must block macOS launch");
            assert!(err.to_string().contains("overlaps denied path"), "{err}");
        }

        Ok(())
    }
}
