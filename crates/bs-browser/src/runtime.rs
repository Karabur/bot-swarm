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

/// Pinned download host and path prefix for Chrome for Testing official archives.
const ALLOWED_CFT_DOWNLOAD_HOST: &str = "storage.googleapis.com";
const ALLOWED_CFT_DOWNLOAD_PREFIX: &str = "/chrome-for-testing-public/";

/// Hard upper bounds on downloaded ZIP size, archive entry count, and total extracted bytes.
const MAX_RUNTIME_ZIP_BYTES: usize = 250 * 1024 * 1024;
const MAX_RUNTIME_ZIP_ENTRIES: usize = 4096;
const MAX_RUNTIME_EXTRACTED_BYTES: u64 = 600 * 1024 * 1024;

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
            .https_only(true)
            .redirect(reqwest::redirect::Policy::limited(3))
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
        if !is_valid_cft_version(&version) {
            return Err(BrowserError::PolicyDenied(format!(
                "refusing invalid Chrome for Testing version `{version}`"
            )));
        }
        let download_url = stable
            .get("downloads")
            .and_then(|d| d.get("chrome-headless-shell"))
            .and_then(|arr| arr.as_array())
            .and_then(|arr| {
                arr.iter().find_map(|entry| {
                    (entry.get("platform").and_then(|p| p.as_str()) == Some(platform))
                        .then(|| {
                            entry
                                .get("url")
                                .and_then(|u| u.as_str())
                                .map(ToOwned::to_owned)
                        })
                        .flatten()
                })
            })
            .ok_or_else(|| {
                BrowserError::RuntimeNotFound(format!(
                    "no chrome-headless-shell download for platform `{platform}`"
                ))
            })?;
        validate_cft_download_url(&download_url)?;

        let mut resp = client
            .get(&download_url)
            .send()
            .await
            .map_err(|e| BrowserError::RuntimeNotFound(format!("download failed: {e}")))?
            .error_for_status()
            .map_err(|e| BrowserError::RuntimeNotFound(format!("download status error: {e}")))?;
        // Re-check final URL after any HTTP redirect.
        validate_cft_download_url(resp.url().as_str())?;

        if let Some(len) = resp.content_length() {
            if len as usize > MAX_RUNTIME_ZIP_BYTES {
                return Err(BrowserError::PolicyDenied(format!(
                    "chrome-headless-shell archive exceeds {} MiB limit",
                    MAX_RUNTIME_ZIP_BYTES / (1024 * 1024)
                )));
            }
        }
        let mut zip_bytes = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| BrowserError::RuntimeNotFound(format!("download read failed: {e}")))?
        {
            if zip_bytes.len().saturating_add(chunk.len()) > MAX_RUNTIME_ZIP_BYTES {
                return Err(BrowserError::PolicyDenied(format!(
                    "chrome-headless-shell archive exceeds {} MiB limit",
                    MAX_RUNTIME_ZIP_BYTES / (1024 * 1024)
                )));
            }
            zip_bytes.extend_from_slice(&chunk);
        }

        let dest = runtimes_dir.join(format!("chrome-headless-shell-{version}"));
        let runtimes_parent = runtimes_dir.to_path_buf();
        let dest_clone = dest.clone();
        let ver_clone = version.clone();
        tokio::task::spawn_blocking(move || {
            extract_and_verify_runtime(&zip_bytes, &runtimes_parent, &dest_clone)
        })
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

/// Validates a Chrome for Testing version string (strictly 1..=4 dotted numeric components).
pub fn is_valid_cft_version(version: &str) -> bool {
    let parts: Vec<&str> = version.split('.').collect();
    (1..=4).contains(&parts.len())
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 8 && p.bytes().all(|b| b.is_ascii_digit()))
}

/// Validates that a Chrome for Testing download URL is strictly HTTPS on Google's official bucket.
pub fn validate_cft_download_url(raw: &str) -> Result<()> {
    let parsed = url::Url::parse(raw)
        .map_err(|e| BrowserError::PolicyDenied(format!("invalid download URL: {e}")))?;
    if parsed.scheme() != "https" {
        return Err(BrowserError::PolicyDenied(
            "chrome-headless-shell download URL must use https://".to_owned(),
        ));
    }
    if parsed.host_str() != Some(ALLOWED_CFT_DOWNLOAD_HOST) {
        return Err(BrowserError::PolicyDenied(format!(
            "refusing chrome-headless-shell download from untrusted host `{}`",
            parsed.host_str().unwrap_or("")
        )));
    }
    if !parsed.path().starts_with(ALLOWED_CFT_DOWNLOAD_PREFIX) {
        return Err(BrowserError::PolicyDenied(
            "refusing chrome-headless-shell download outside official chrome-for-testing-public path"
                .to_owned(),
        ));
    }
    Ok(())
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

fn parse_version_key(dir: &Path) -> Vec<u64> {
    dir.file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_prefix("chrome-headless-shell-"))
        .map(|v| {
            v.split('.')
                .map(|part| part.parse::<u64>().unwrap_or(0))
                .collect()
        })
        .unwrap_or_default()
}

fn find_managed_runtime(runtimes_dir: &Path) -> Option<BrowserRuntime> {
    let entries = fs::read_dir(runtimes_dir).ok()?;
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.is_dir()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("chrome-headless-shell-"))
        })
        .collect();
    dirs.sort_by_key(|a| std::cmp::Reverse(parse_version_key(a)));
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
    for entry in WalkDir::new(dir)
        .max_depth(3)
        .follow_links(false)
        .follow_root_links(false)
        .into_iter()
        .flatten()
    {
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

fn extract_and_verify_runtime(zip_bytes: &[u8], runtimes_dir: &Path, dest: &Path) -> Result<()> {
    fs::create_dir_all(runtimes_dir)?;
    let staging = runtimes_dir.join(format!(
        ".staging-{}",
        ulid::Ulid::new().to_string().to_lowercase()
    ));
    let res = (|| -> Result<()> {
        extract_zip_securely(zip_bytes, &staging)?;
        let exe = find_headless_shell_in_dir(&staging).ok_or_else(|| {
            BrowserError::RuntimeNotFound(
                "downloaded archive did not contain `chrome-headless-shell`".to_owned(),
            )
        })?;
        #[cfg(target_os = "macos")]
        verify_macos_codesign(&exe)?;
        #[cfg(not(target_os = "macos"))]
        let _ = exe;

        if dest.exists() {
            fs::remove_dir_all(dest)?;
        }
        fs::rename(&staging, dest)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    res
}

#[cfg(target_os = "macos")]
fn verify_macos_codesign(exe: &Path) -> Result<()> {
    let status = std::process::Command::new("/usr/bin/codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(exe)
        .status()
        .map_err(|e| BrowserError::PolicyDenied(format!("codesign verification failed: {e}")))?;
    if !status.success() {
        return Err(BrowserError::PolicyDenied(
            "downloaded chrome-headless-shell failed macOS codesign verification".to_owned(),
        ));
    }
    Ok(())
}

fn extract_zip_securely(zip_bytes: &[u8], dest: &Path) -> Result<()> {
    let cursor = io::Cursor::new(zip_bytes);
    let mut archive = zip::ZipArchive::new(cursor)
        .map_err(|e| BrowserError::RuntimeNotFound(format!("invalid zip archive: {e}")))?;
    if archive.len() > MAX_RUNTIME_ZIP_ENTRIES {
        return Err(BrowserError::PolicyDenied(format!(
            "zip archive exceeds maximum {MAX_RUNTIME_ZIP_ENTRIES} entries"
        )));
    }
    fs::create_dir_all(dest)?;

    let mut total_extracted: u64 = 0;
    for i in 0..archive.len() {
        let mut file = archive
            .by_index(i)
            .map_err(|e| BrowserError::RuntimeNotFound(format!("zip entry error: {e}")))?;
        if file.is_symlink() {
            return Err(BrowserError::PolicyDenied(
                "zip archive contains forbidden symlink entry".to_owned(),
            ));
        }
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
            let remaining = MAX_RUNTIME_EXTRACTED_BYTES.saturating_sub(total_extracted);
            let mut limited = io::Read::take(&mut file, remaining.saturating_add(1));
            let mut opts = fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.custom_flags(libc::O_NOFOLLOW);
            }
            let mut out = opts.open(&out_path)?;
            let copied = io::copy(&mut limited, &mut out)?;
            total_extracted = total_extracted.saturating_add(copied);
            if total_extracted > MAX_RUNTIME_EXTRACTED_BYTES {
                return Err(BrowserError::PolicyDenied(format!(
                    "zip archive exceeds {} MiB extracted size limit",
                    MAX_RUNTIME_EXTRACTED_BYTES / (1024 * 1024)
                )));
            }
            #[cfg(unix)]
            if let Some(mode) = file.unix_mode() {
                // Never allow group/world write bits or setuid/setgid.
                let safe_mode = mode & 0o755;
                let _ = fs::set_permissions(&out_path, fs::Permissions::from_mode(safe_mode));
            }
        }
    }
    Ok(())
}

/// Hardened Chromium managed policy JSON (mounted read-only where supported).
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
