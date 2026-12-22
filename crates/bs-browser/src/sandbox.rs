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
    /// Explicit core + user deny list (always placed last on macOS, never bound on Linux).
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

/// Validates that no browser writable/readable root overlaps any denied path or exposes a broad
/// host root such as `$HOME`, `/`, or `/tmp`.
fn validate_paths_against_denies(input: &BrowserSandboxInput) -> Result<()> {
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

    for path in [&user_data_dir, &tmp_dir, &downloads_dir, &uploads_dir] {
        if let Some(d) = denied_canon
            .iter()
            .find(|d| *path == **d || path.starts_with(d) || d.starts_with(path))
        {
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
        .find(|d| runtime_root == **d || runtime_root.starts_with(d) || d.starts_with(&runtime_root))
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
        lines.push(format!("(allow file-read* (subpath \"{}\"))", escape_sbpl(sys)?));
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

    lines.push(";; Network: TCP to Core's localhost BrowserEgressProxy port ONLY (no UDP, no external)".to_owned());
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
            if !writable_roots.iter().any(|w| w.starts_with(&c)) && !runtime_root.starts_with(&c) {
                denied_set.insert(c);
            }
        }
    }
    // Also deny sibling profiles under the parent `active/` directory if `active_dir` is inside one.
    if let Some(active_parent) = active_dir.parent() {
        if let Some(browsers_root) = active_parent.parent() {
            let profiles_sibling = canonicalize_best_effort(&browsers_root.join("profiles"));
            if !writable_roots.iter().any(|w| w.starts_with(&profiles_sibling)) {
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

/// Fail-closed on Linux: `bwrap` without `--unshare-net` shares the host network namespace and
/// would allow Chromium (running with `--no-sandbox`) to bypass `BrowserEgressProxy` and reach
/// localhost, RFC 1918, cloud metadata, and abstract Unix sockets—strictly weaker than the Bot's
/// own sandbox. Refuse to launch until a netns-isolated UDS/slirp proxy bridge is in place.
#[cfg(target_os = "linux")]
fn build_linux_bwrap_command(_input: &BrowserSandboxInput) -> Result<BrowserSandboxCommand> {
    Err(BrowserError::Sandbox(
        "Linux browser sandbox refuses to launch without `--unshare-net` proxy bridging \
         (sharing the host network namespace would bypass BrowserEgressProxy and SSRF guards)"
            .to_owned(),
    ))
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
    let text = path.to_str().ok_or_else(|| {
        BrowserError::Sandbox(format!("non-UTF-8 path: {}", path.display()))
    })?;
    escape_sbpl(text)
}

#[cfg(target_os = "macos")]
fn escape_sbpl_regex_literal(raw: &str) -> Result<String> {
    let mut out = String::with_capacity(raw.len() + 8);
    for ch in raw.chars() {
        if ch == '\0' {
            return Err(BrowserError::Sandbox("NUL byte in sandbox regex".to_owned()));
        }
        if matches!(
            ch,
            '.' | '^' | '$' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '\\' | '"'
        ) {
            out.push('\\');
        }
        out.push(ch);
    }
    Ok(out)
}
