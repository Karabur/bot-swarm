//! Managed `chrome-headless-shell` runtime discovery, 1-click installer, and hardened
//! Chromium policies/flags (`Plan 13`).
//!
//! Bot Swarm deliberately **never** launches the user's personal `/Applications/Google Chrome.app`:
//! - Desktop Chrome shares the `com.google.Chrome` bundle ID (entangling macOS TCC/Keychain
//!   prompts with the user's personal browser) and creates AppKit `NSWindow`s that crash when
//!   `WindowServer` is denied by Seatbelt.
//! - Google's official `chrome-headless-shell` (Chrome for Testing) is a standalone headless
//!   CLI binary with no `.app` bundle, no AppKit UI, no LaunchServices requirement, lower RAM,
//!   and clean `EXIT_CODE=0` shutdown with zero macOS popups or crash dialogs.

use std::fs;
use std::io;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

use crate::error::{BrowserError, Result};

/// Optional environment variable pointing explicitly at a `chrome-headless-shell` / Chromium binary.
pub const BROWSER_BINARY_ENV: &str = "BOT_SWARM_CHROME_BIN";

/// Official Google Chrome for Testing manifest URL for stable `chrome-headless-shell` builds.
pub const CHROME_FOR_TESTING_STABLE_URL: &str =
    "https://googlechromelabs.github.io/chrome-for-testing/last-known-good-versions-with-downloads.json";

/// Resolved `chrome-headless-shell` executable and its read-only runtime root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserRuntime {
    /// Executable path passed to `sandbox-exec` / `bwrap`.
    pub executable: PathBuf,
    /// Directory tree exposed read-only to the sandboxed browser.
    pub readable_root: PathBuf,
    /// Human-readable source (`managed`, `env`, `system-headless-shell`).
    pub source: String,
    /// Installed version string if known (e.g. `"159.0.8154.112"`).
    pub version: Option<String>,
    /// `true` when the executable is `chrome-headless-shell` (natively headless; no `--headless=new`).
    pub is_headless_shell: bool,
}

impl BrowserRuntime {
    /// Discovers Bot Swarm's managed `chrome-headless-shell` runtime (never touching the user's
    /// personal `/Applications/Google Chrome.app`).
    ///
    /// Search order:
    /// 1. `BOT_SWARM_CHROME_BIN` environment override (if set).
    /// 2. Managed runtime under `runtimes_dir` (or `~/.bot-swarm/browsers/runtimes/`).
    /// 3. Standalone `chrome-headless-shell` binary on `PATH` (if pre-installed on Linux/macOS).
    pub fn discover(runtimes_dir: Option<&Path>) -> Result<Self> {
        if let Some(env_path) = std::env::var_os(BROWSER_BINARY_ENV).filter(|v| !v.is_empty()) {
            let exe = PathBuf::from(env_path);
            if exe.is_file() {
                let is_hs = is_headless_shell_path(&exe);
                return Ok(Self {
                    readable_root: bundle_root_for(&exe),
                    executable: exe,
                    source: "env".to_owned(),
                    version: None,
                    is_headless_shell: is_hs,
                });
            }
        }

        if let Some(dir) = runtimes_dir {
            if let Some(found) = find_managed_runtime(dir) {
                return Ok(found);
            }
        }

        if let Some(default_dir) = default_runtimes_dir() {
            if runtimes_dir != Some(default_dir.as_path()) {
                if let Some(found) = find_managed_runtime(&default_dir) {
                    return Ok(found);
                }
            }
        }

        if let Some(exe) = find_in_path("chrome-headless-shell") {
            return Ok(Self {
                readable_root: bundle_root_for(&exe),
                executable: exe,
                source: "system-headless-shell".to_owned(),
                version: None,
                is_headless_shell: true,
            });
        }

        Err(BrowserError::RuntimeNotFound(
            "managed `chrome-headless-shell` runtime is not installed yet; install it in Settings -> Browser & Secrets or run `bot-swarm-daemon browser runtime install`".to_owned(),
        ))
    }

    /// Downloads and installs the latest Stable official Google `chrome-headless-shell` into
    /// `<runtimes_dir>/chrome-headless-shell-<version>/` for the current OS & CPU architecture.
    pub async fn install_managed_headless_shell(runtimes_dir: &Path) -> Result<Self> {
        let platform = current_cft_platform().ok_or_else(|| {
            BrowserError::RuntimeNotFound(format!(
                "unsupported OS/arch for chrome-headless-shell: {}/{}",
                std::env::consts::OS,
                std::env::consts::ARCH
            ))
        })?;

        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(180))
            .build()
            .map_err(|e| BrowserError::RuntimeNotFound(format!("HTTP client error: {e}")))?;

        let manifest: serde_json::Value = client
            .get(CHROME_FOR_TESTING_STABLE_URL)
            .send()
            .await
            .map_err(|e| BrowserError::RuntimeNotFound(format!("manifest fetch failed: {e}")))?
            .error_for_status()
            .map_err(|e| BrowserError::RuntimeNotFound(format!("manifest status error: {e}")))?
            .json()
            .await
            .map_err(|e| BrowserError::RuntimeNotFound(format!("invalid manifest JSON: {e}")))?;

        let stable = manifest
            .get("channels")
            .and_then(|c| c.get("Stable"))
            .ok_or_else(|| BrowserError::RuntimeNotFound("missing Stable channel".to_owned()))?;
        let version = stable
            .get("version")
            .and_then(|v| v.as_str())
            .ok_or_else(|| BrowserError::RuntimeNotFound("missing Stable version".to_owned()))?
            .to_owned();
        let download_url = stable
            .get("downloads")
            .and_then(|d| d.get("chrome-headless-shell"))
            .and_then(|arr| arr.as_array())
            .and_then(|arr| {
                arr.iter().find_map(|entry| {
                    (entry.get("platform").and_then(|p| p.as_str()) == Some(platform))
                        .then(|| entry.get("url").and_then(|u| u.as_str()).map(ToOwned::to_owned))
                        .flatten()
                })
            })
            .ok_or_else(|| {
                BrowserError::RuntimeNotFound(format!(
                    "no chrome-headless-shell download for platform `{platform}`"
                ))
            })?;

        let zip_bytes = client
            .get(&download_url)
            .send()
            .await
            .map_err(|e| BrowserError::RuntimeNotFound(format!("download failed: {e}")))?
            .error_for_status()
            .map_err(|e| BrowserError::RuntimeNotFound(format!("download status error: {e}")))?
            .bytes()
            .await
            .map_err(|e| BrowserError::RuntimeNotFound(format!("download read failed: {e}")))?;

        let dest = runtimes_dir.join(format!("chrome-headless-shell-{version}"));
        let dest_clone = dest.clone();
        let ver_clone = version.clone();
        tokio::task::spawn_blocking(move || extract_zip_securely(&zip_bytes, &dest_clone))
            .await
            .map_err(|e| BrowserError::RuntimeNotFound(format!("extract join error: {e}")))??;

        let exe = find_headless_shell_in_dir(&dest).ok_or_else(|| {
            BrowserError::RuntimeNotFound(format!(
                "extracted archive in `{}` did not contain `chrome-headless-shell`",
                dest.display()
            ))
        })?;
        Ok(Self {
            readable_root: bundle_root_for(&exe),
            executable: exe,
            source: "managed".to_owned(),
            version: Some(ver_clone),
            is_headless_shell: true,
        })
    }
}

fn current_cft_platform() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Some("mac-arm64"),
        ("macos", "x86_64") => Some("mac-x64"),
        ("linux", "x86_64") => Some("linux64"),
        ("linux", "aarch64") => Some("linux-arm64"),
        _ => None,
    }
}

fn default_runtimes_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").filter(|v| !v.is_empty())?;
    Some(PathBuf::from(home).join(".bot-swarm/browsers/runtimes"))
}

fn is_headless_shell_path(exe: &Path) -> bool {
    exe.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.contains("headless-shell") || n.contains("headless_shell"))
}

fn find_managed_runtime(runtimes_dir: &Path) -> Option<BrowserRuntime> {
    let entries = fs::read_dir(runtimes_dir).ok()?;
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    dirs.reverse();
    for dir in dirs {
        if let Some(exe) = find_headless_shell_in_dir(&dir) {
            let version = dir
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_prefix("chrome-headless-shell-"))
                .map(ToOwned::to_owned);
            return Some(BrowserRuntime {
                readable_root: bundle_root_for(&exe),
                executable: exe,
                source: "managed".to_owned(),
                version,
                is_headless_shell: true,
            });
        }
    }
    None
}

fn find_headless_shell_in_dir(dir: &Path) -> Option<PathBuf> {
    for entry in WalkDir::new(dir).max_depth(3).follow_links(false).into_iter().flatten() {
        if entry.file_type().is_file()
            && entry
                .file_name()
                .to_str()
                .is_some_and(|n| n == "chrome-headless-shell")
        {
            return Some(entry.into_path());
        }
    }
    None
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let cand = dir.join(name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

fn bundle_root_for(exe: &Path) -> PathBuf {
    for ancestor in exe.ancestors() {
        if ancestor
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("app"))
        {
            return ancestor.to_path_buf();
        }
    }
    exe.parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| exe.to_path_buf())
}

fn extract_zip_securely(zip_bytes: &[u8], dest: &Path) -> Result<()> {
    let cursor = io::Cursor::new(zip_bytes);
    let mut archive = zip::ZipArchive::new(cursor)
        .map_err(|e| BrowserError::RuntimeNotFound(format!("invalid zip archive: {e}")))?;
    fs::create_dir_all(dest)?;

    for i in 0..archive.len() {
        let mut file = archive
            .by_index(i)
            .map_err(|e| BrowserError::RuntimeNotFound(format!("zip entry error: {e}")))?;
        let Some(rel) = file.enclosed_name() else {
            return Err(BrowserError::PolicyDenied(
                "zip archive contains unsafe path traversal".to_owned(),
            ));
        };
        let out_path = dest.join(rel);
        if file.is_dir() {
            fs::create_dir_all(&out_path)?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut out = fs::File::create(&out_path)?;
            io::copy(&mut file, &mut out)?;
            #[cfg(unix)]
            if let Some(mode) = file.unix_mode() {
                let _ = fs::set_permissions(&out_path, fs::Permissions::from_mode(mode & 0o777));
            }
        }
    }
    Ok(())
}

/// Hardened Chromium managed policy JSON written read-only into each active browser session.
pub fn managed_chromium_policy_json() -> serde_json::Value {
    serde_json::json!({
        "PasswordManagerEnabled": false,
        "AutofillAddressEnabled": false,
        "AutofillCreditCardEnabled": false,
        "SyncDisabled": true,
        "BrowserSignin": 0,
        "ExtensionInstallBlocklist": ["*"],
        "DefaultFileSystemReadGuardSetting": 2,
        "DefaultFileSystemWriteGuardSetting": 2,
        "DefaultGeolocationSetting": 2,
        "DefaultNotificationsSetting": 2,
        "DefaultMediaStreamSetting": 2,
        "DefaultWebBluetoothGuardSetting": 2,
        "DefaultWebUsbGuardSetting": 2,
        "URLBlocklist": [
            "file://*",
            "chrome://*",
            "chrome-extension://*",
            "devtools://*",
            "javascript:*"
        ]
    })
}

/// Standard hardened Chromium CLI flags for headless, OS-sandboxed, pipe-controlled runs.
pub fn hardened_chromium_args(
    user_data_dir: &Path,
    proxy_url: &str,
    crash_dumps_dir: &Path,
    is_headless_shell: bool,
    disable_inner_sandbox: bool,
) -> Vec<String> {
    let mut args = Vec::with_capacity(24);
    if !is_headless_shell {
        args.push("--headless=new".to_owned());
    }
    if disable_inner_sandbox {
        args.push("--no-sandbox".to_owned());
    }
    args.extend([
        "--disable-gpu".to_owned(),
        "--use-mock-keychain".to_owned(),
        "--password-store=basic".to_owned(),
        "--no-first-run".to_owned(),
        "--no-default-browser-check".to_owned(),
        "--disable-extensions".to_owned(),
        "--disable-background-networking".to_owned(),
        "--disable-sync".to_owned(),
        "--disable-component-update".to_owned(),
        "--disable-default-apps".to_owned(),
        "--disable-client-side-phishing-detection".to_owned(),
        "--disable-crash-reporter".to_owned(),
        "--disable-breakpad".to_owned(),
        format!("--crash-dumps-dir={}", crash_dumps_dir.display()),
        "--disable-quic".to_owned(),
        "--disable-features=Translate,OptimizationHints,MediaRouter,DialMediaRouteProvider,PasswordManager".to_owned(),
        "--metrics-recording-only".to_owned(),
        "--mute-audio".to_owned(),
        "--js-flags=--max-old-space-size=512".to_owned(),
        format!("--proxy-server={proxy_url}"),
        // Force ALL destinations, including localhost, through Core's BrowserEgressProxy.
        "--proxy-bypass-list=<-loopback>".to_owned(),
        "--remote-debugging-pipe".to_owned(),
        format!("--user-data-dir={}", user_data_dir.display()),
        "about:blank".to_owned(),
    ]);
    args
}
