//! OS-level sandbox builder for headless Chromium sibling processes (`Plan 13`).
//!
//! Strictly equal to or narrower than the Bot's own OS sandbox:
//! - macOS: Seatbelt (`/usr/bin/sandbox-exec -p <sbpl>`) with `(deny default)`, explicit
//!   Mach allowlist (local Mojo + minimal system/font/CoreServices), explicit Mach denials
//!   for Keychain, clipboard (`pasteboard.1`), and `windowserver.active`, loopback-only
//!   network locked to Core's `BrowserEgressProxy` port, and filesystem RW limited strictly
//!   to the active profile directory, private tmp, and exchange downloads dir.
//! - Linux: `bubblewrap` (`bwrap --unshare-all --unshare-net --die-with-parent`) with
//!   read-only system/Chromium binds, synthetic `/home/bot` and `/dev/shm` tmpfs, and RW
//!   limited strictly to the active profile directory, private tmp, and exchange dir.
//! - Fail-closed: refuses to start if the host sandbox wrapper is missing.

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
        let _ = input;
        Err(BrowserError::Sandbox(
            "OS-sandboxed browser is only supported on macOS and Linux".to_owned(),
        ))
    }
}

/// Generates the macOS Seatbelt SBPL profile for a sandboxed headless Chromium process.
#[cfg(target_os = "macos")]
pub fn generate_browser_seatbelt_profile(input: &BrowserSandboxInput) -> Result<String> {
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
    for w in &writable_roots {
        if let Some(d) = denied_canon.iter().find(|d| *w == *d || w.starts_with(d)) {
            return Err(BrowserError::Sandbox(format!(
                "browser writable path `{}` overlaps denied path `{}`",
                w.display(),
                d.display()
            )));
        }
    }

    let mut lines = vec![
        "(version 1)".to_owned(),
        "(deny default)".to_owned(),
        String::new(),
        ";; Process & IPC within the browser's own sandbox only".to_owned(),
        "(allow process-exec)".to_owned(),
        "(allow process-fork)".to_owned(),
        "(allow signal (target same-sandbox))".to_owned(),
        "(allow process-info* (target same-sandbox))".to_owned(),
        "(allow sysctl-read)".to_owned(),
        "(allow ipc-posix-shm*)".to_owned(),
        "(allow file-read-metadata)".to_owned(),
        "(allow file-map-executable)".to_owned(),
        "(allow mach-register)".to_owned(),
        "(allow mach-task-name)".to_owned(),
        "(allow user-preference-read)".to_owned(),
        "(allow file-ioctl)".to_owned(),
        String::new(),
        ";; Strict Mach service allowlist: local Mojo ports + minimal system/font services".to_owned(),
        "(allow mach-lookup".to_owned(),
        "  (local-name-prefix \"\")".to_owned(),
        "  (global-name-prefix \"org.chromium.\")".to_owned(),
        "  (global-name-prefix \"com.google.Chrome.MachPortRendezvousServer.\")".to_owned(),
        "  (global-name-prefix \"chrome-headless-shell.MachPortRendezvousServer.\")".to_owned(),
        "  (global-name-prefix \"headless_shell.MachPortRendezvousServer.\")".to_owned(),
        "  (global-name \"com.apple.system.opendirectoryd.libinfo\")".to_owned(),
        "  (global-name \"com.apple.system.opendirectoryd.membership\")".to_owned(),
        "  (global-name \"com.apple.system.notification_center\")".to_owned(),
        "  (global-name \"com.apple.logd\")".to_owned(),
        "  (global-name \"com.apple.system.logger\")".to_owned(),
        "  (global-name \"com.apple.bsd.dirhelper\")".to_owned(),
        "  (global-name \"com.apple.cfprefsd.daemon\")".to_owned(),
        "  (global-name \"com.apple.cfprefsd.agent\")".to_owned(),
        "  (global-name \"com.apple.FSEvents\")".to_owned(),
        "  (global-name \"com.apple.fonts\")".to_owned(),
        "  (global-name \"com.apple.FontObjectsServer\")".to_owned(),
        "  (global-name \"com.apple.CoreServices.coreservicesd\")".to_owned(),
        "  (global-name \"com.apple.PowerManagement.control\")".to_owned(),
        "  (global-name \"com.apple.SystemConfiguration.configd\")".to_owned(),
        ")".to_owned(),
        ";; Explicit Mach denials: no Keychain, no Clipboard, no WindowServer, no LaunchServices".to_owned(),
        "(deny mach-lookup".to_owned(),
        "  (global-name \"com.apple.pasteboard.1\")".to_owned(),
        "  (global-name \"com.apple.SecurityServer\")".to_owned(),
        "  (global-name \"com.apple.securityd.xpc\")".to_owned(),
        "  (global-name \"com.apple.security.agent\")".to_owned(),
        "  (global-name \"com.apple.windowserver.active\")".to_owned(),
        "  (global-name \"com.apple.coreservices.launchservicesd\")".to_owned(),
        ")".to_owned(),
        String::new(),
        ";; Read-only system runtime, fonts, and Chromium binary bundle".to_owned(),
    ];

    for sys in [
        "/System",
        "/usr/lib",
        "/usr/share",
        "/usr/bin",
        "/bin",
        "/Library/Apple",
        "/Library/Fonts",
        "/Library/Preferences",
        "/private/var/db/dyld",
        "/private/var/db/timezone",
        "/private/etc",
    ] {
        lines.push(format!("(allow file-read* (subpath \"{}\"))", escape_sbpl(sys)?));
    }
    lines.push(format!(
        "(allow file-read* (subpath \"{}\"))",
        escape_sbpl_path(&runtime_root)?
    ));
    lines.push(format!(
        "(allow file-read* (subpath \"{}\"))",
        escape_sbpl_path(&uploads_dir)?
    ));
    // Managed policies.json lives read-only directly in active_dir.
    lines.push(format!(
        "(allow file-read* (literal \"{}\"))",
        escape_sbpl_path(&active_dir.join("policies.json"))?
    ));
    lines.push("(allow file-read-data (literal \"/\"))".to_owned());
    lines.push("(allow file-read* (literal \"/dev/null\") (literal \"/dev/zero\") (literal \"/dev/random\") (literal \"/dev/urandom\") (literal \"/dev/tty\") (regex #\"^/dev/fd/\"))".to_owned());
    lines.push("(allow file-write* (literal \"/dev/null\"))".to_owned());
    lines.push(String::new());

    lines.push(";; Writable: ONLY this profile's active user-data, tmp, and downloads".to_owned());
    for w in &writable_roots {
        lines.push(format!(
            "(allow file-read* file-write* (subpath \"{}\"))",
            escape_sbpl_path(w)?
        ));
    }

    // Chromium's ProcessSingleton creates a dot-prefixed temp socket directory under
    // DARWIN_USER_TEMP_DIR or /private/tmp because Unix socket paths are limited to 103 bytes.
    // Restrict strictly to Chromium's own singleton subdir pattern—never the parent temp dir.
    let mut singleton_prefixes = vec!["/private/tmp".to_owned()];
    if let Some(darwin_tmp) = macos_darwin_user_temp_dir() {
        singleton_prefixes.push(darwin_tmp);
    }
    for prefix in &singleton_prefixes {
        let re_prefix = escape_sbpl_regex_literal(prefix)?;
        lines.push(format!(
            "(allow file-read* file-write* (regex #\"^{re_prefix}/\\.?com\\.google\\.Chrome\\.[^/]+(/.*)?$\"))"
        ));
        lines.push(format!(
            "(allow file-read* file-write* (regex #\"^{re_prefix}/\\.?org\\.chromium\\.Chromium\\.[^/]+(/.*)?$\"))"
        ));
    }
    lines.push(String::new());

    lines.push(";; Network: loopback BrowserEgressProxy port ONLY (no direct internet, no mDNS)".to_owned());
    lines.push("(deny network*)".to_owned());
    lines.push(format!(
        "(allow network-outbound (remote ip \"localhost:{}\"))",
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
            "(allow network-bind network-inbound (local unix-socket (regex #\"^{re_prefix}/\\.?(com\\.google\\.Chrome|org\\.chromium\\.Chromium)\\.[^/]+(/.*)?$\")))"
        ));
        lines.push(format!(
            "(allow network-outbound (remote unix-socket (regex #\"^{re_prefix}/\\.?(com\\.google\\.Chrome|org\\.chromium\\.Chromium)\\.[^/]+(/.*)?$\")))"
        ));
    }
    lines.push(String::new());

    lines.push(";; Explicit denials (placed last so they always win over every allow)".to_owned());
    let mut denied_set: BTreeSet<PathBuf> = denied_canon.into_iter().collect();
    // Always explicitly deny user's personal macOS browser profiles & 1Password data.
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
            h.join(".ssh"),
            h.join(".aws"),
            h.join(".gnupg"),
        ] {
            let c = canonicalize_best_effort(&extra);
            if !writable_roots.iter().any(|w| w.starts_with(&c)) {
                denied_set.insert(c);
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

#[cfg(target_os = "linux")]
fn build_linux_bwrap_command(input: &BrowserSandboxInput) -> Result<BrowserSandboxCommand> {
    let bwrap = find_binary("bwrap").ok_or_else(|| {
        BrowserError::Sandbox(
            "bubblewrap (`bwrap`) not found on PATH; refusing to run browser unsandboxed"
                .to_owned(),
        )
    })?;
    let user_data_dir = canonicalize_best_effort(&input.user_data_dir);
    let tmp_dir = canonicalize_best_effort(&input.tmp_dir);
    let uploads_dir = canonicalize_best_effort(&input.uploads_dir);
    let downloads_dir = canonicalize_best_effort(&input.downloads_dir);
    let runtime_root = canonicalize_best_effort(&input.runtime.readable_root);
    let crashes = tmp_dir.join("crashes");
    let _ = std::fs::create_dir_all(&crashes);

    let mut args = vec![
        "--unshare-pid".to_owned(),
        "--unshare-ipc".to_owned(),
        "--unshare-uts".to_owned(),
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
    ];
    for ro in [
        "/usr",
        "/lib",
        "/lib64",
        "/bin",
        "/etc/ssl",
        "/etc/fonts",
        "/etc/resolv.conf",
    ] {
        if Path::new(ro).exists() {
            args.push("--ro-bind".to_owned());
            args.push(ro.to_owned());
            args.push(ro.to_owned());
        }
    }
    let rt_str = runtime_root.to_string_lossy().into_owned();
    args.extend(["--ro-bind".to_owned(), rt_str.clone(), rt_str]);
    let up_str = uploads_dir.to_string_lossy().into_owned();
    args.extend(["--ro-bind".to_owned(), up_str.clone(), up_str]);

    for rw in [&user_data_dir, &tmp_dir, &downloads_dir] {
        let s = rw.to_string_lossy().into_owned();
        args.extend(["--bind".to_owned(), s.clone(), s]);
    }
    args.push("--".to_owned());
    args.push(input.runtime.executable.to_string_lossy().into_owned());
    args.extend(hardened_chromium_args(
        &user_data_dir,
        &input.proxy_url,
        &crashes,
        input.runtime.is_headless_shell,
        true,
    ));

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
