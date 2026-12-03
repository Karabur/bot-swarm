//! Live update for locally built, versioned installs (`./run.sh`).
//!
//! `./run.sh` installs every build into its own immutable directory and atomically repoints a
//! `current` symlink at the newest one:
//!
//! ```text
//! <install root>/versions/<build id>/Bot Swarm.app
//! <install root>/current -> versions/<build id>
//! ```
//!
//! A running app keeps executing from its own version directory, which is never modified, so a
//! new build can be installed at any time. This module polls `current` and, when it points to a
//! different build, records a [`PendingUpdate`] so the tray can offer *Restart to Update*.
//! Restarting starts a small detached helper that waits for this process to exit before it
//! opens the new bundle, so two instances never share `state.db` or the tray.
//!
//! User data in `~/.bot-swarm` (including `packages/local/` overrides) lives outside the install
//! root and is never touched by an update. When the app is not running from a versioned install
//! (for example `cargo run` or `target/release/bundle`), live update is disabled quietly.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;
use tauri::{AppHandle, Manager};

/// Build ID embedded at compile time by `build.rs`
/// (`<version>+<git sha>[-dirty][-debug]-<UTC timestamp>`).
pub const BUILD_ID: &str = env!("BOT_SWARM_BUILD_ID");

/// Name of the directory under the install root that holds one directory per build.
pub const VERSIONS_DIR_NAME: &str = "versions";

/// Name of the symlink under the install root that points at the active build.
pub const CURRENT_LINK_NAME: &str = "current";

/// Set to `0` (or `false`/`off`) to turn the `current` watcher off.
pub const DISABLE_ENV: &str = "BOT_SWARM_LIVE_UPDATE";

/// How often the watcher checks the `current` symlink.
pub const POLL_INTERVAL: Duration = Duration::from_secs(5);

/// Program the relaunch helper uses to open the new bundle.
const MACOS_OPEN: &str = "/usr/bin/open";

/// Waits (at most 10 minutes) for PID `$1` to exit, then runs `$2 -n $3` in the background.
/// The outer shell exits at once, so the caller can reap it and the helper outlives the app.
const RELAUNCH_SCRIPT: &str = r#"pid="$1"; launcher="$2"; app="$3"
(
  i=0
  while kill -0 "$pid" 2>/dev/null && [ "$i" -lt 3000 ]; do
    sleep 0.2
    i=$((i + 1))
  done
  exec "$launcher" -n "$app"
) </dev/null >/dev/null 2>&1 &
"#;

/// Parsed form of a build ID such as `0.1.0+fc8d5a9-dirty-20261201T175100Z`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildId {
    pub version: String,
    pub git_sha: String,
    pub dirty: bool,
    pub debug: bool,
    /// UTC timestamp in `YYYYMMDDTHHMMSSZ` form.
    pub timestamp: String,
}

impl BuildId {
    /// Parses `<version>+<sha>[-dirty][-debug]-<YYYYMMDDTHHMMSSZ>`. Returns `None` for any other
    /// shape.
    pub fn parse(raw: &str) -> Option<Self> {
        let (version, meta) = raw.split_once('+')?;
        let (head, timestamp) = meta.rsplit_once('-')?;
        if version.is_empty() || !is_build_timestamp(timestamp) {
            return None;
        }
        let mut parts = head.split('-');
        let git_sha = parts.next().filter(|s| !s.is_empty())?;
        let mut dirty = false;
        let mut debug = false;
        for flag in parts {
            match flag {
                "dirty" if !dirty => dirty = true,
                "debug" if !debug => debug = true,
                _ => return None,
            }
        }
        Some(Self {
            version: version.to_owned(),
            git_sha: git_sha.to_owned(),
            dirty,
            debug,
            timestamp: timestamp.to_owned(),
        })
    }

    /// Short human label, for example `0.1.0+fc8d5a9-dirty, 2026-12-01 17:51 UTC`.
    pub fn label(&self) -> String {
        let t = &self.timestamp;
        let mut out = format!("{}+{}", self.version, self.git_sha);
        if self.dirty {
            out.push_str("-dirty");
        }
        if self.debug {
            out.push_str("-debug");
        }
        out.push_str(&format!(
            ", {}-{}-{} {}:{} UTC",
            &t[0..4],
            &t[4..6],
            &t[6..8],
            &t[9..11],
            &t[11..13]
        ));
        out
    }
}

fn is_build_timestamp(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 16
        && b[8] == b'T'
        && b[15] == b'Z'
        && b[..8].iter().all(u8::is_ascii_digit)
        && b[9..15].iter().all(u8::is_ascii_digit)
}

/// Human label for a raw build ID; falls back to the raw string when it does not parse.
pub fn build_label(raw: &str) -> String {
    BuildId::parse(raw).map_or_else(|| raw.to_owned(), |id| id.label())
}

/// Where this process runs from inside a versioned install root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallLayout {
    /// Install root (contains `versions/` and `current`).
    pub root: PathBuf,
    /// `<root>/versions/<build id>` this process runs from.
    pub version_dir: PathBuf,
    /// File name of the bundle inside each version directory (`Bot Swarm.app`).
    pub app_bundle_name: String,
}

impl InstallLayout {
    /// Derives the layout from an executable path of the form
    /// `<root>/versions/<build id>/<Name>.app/Contents/MacOS/<binary>`.
    ///
    /// Pass a canonical path (symlinks resolved). Returns `None` for any other location.
    pub fn from_executable(exe: &Path) -> Option<Self> {
        let macos_dir = exe.parent()?;
        let contents_dir = macos_dir.parent()?;
        let app_dir = contents_dir.parent()?;
        let version_dir = app_dir.parent()?;
        let versions_dir = version_dir.parent()?;
        let root = versions_dir.parent()?;

        let named = |p: &Path, name: &str| p.file_name().is_some_and(|n| n == name);
        if !named(macos_dir, "MacOS")
            || !named(contents_dir, "Contents")
            || !named(versions_dir, VERSIONS_DIR_NAME)
            || app_dir.extension().is_none_or(|ext| ext != "app")
        {
            return None;
        }
        let app_bundle_name = app_dir.file_name()?.to_str()?.to_owned();
        Some(Self {
            root: root.to_path_buf(),
            version_dir: version_dir.to_path_buf(),
            app_bundle_name,
        })
    }

    /// Layout of the running process, or `None` when it is not a versioned install.
    pub fn detect() -> Option<Self> {
        let exe = std::env::current_exe().ok()?;
        let exe = fs::canonicalize(&exe).unwrap_or(exe);
        Self::from_executable(&exe)
    }

    /// `<root>/current`.
    pub fn current_link(&self) -> PathBuf {
        self.root.join(CURRENT_LINK_NAME)
    }

    /// Build ID (directory name) of the running version.
    pub fn running_build(&self) -> String {
        dir_name(&self.version_dir)
    }
}

fn dir_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// A newer (or rolled-back) build that `current` points to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingUpdate {
    /// Build ID (version directory name) that `current` points to.
    pub build_id: String,
    /// Canonical path of the `.app` bundle to launch.
    pub app_path: PathBuf,
}

impl PendingUpdate {
    /// Human label for the pending build.
    pub fn label(&self) -> String {
        build_label(&self.build_id)
    }
}

/// Resolves `<root>/current` to a canonical version directory, if it exists.
pub fn resolve_current_version_dir(root: &Path) -> Option<PathBuf> {
    let target = fs::canonicalize(root.join(CURRENT_LINK_NAME)).ok()?;
    target.is_dir().then_some(target)
}

/// Decides whether `current` points to a build other than the running one.
///
/// Returns `None` when `current` is missing, points to this build, or points to a directory
/// without a complete `.app` bundle.
pub fn check_for_update(layout: &InstallLayout) -> Option<PendingUpdate> {
    let target = resolve_current_version_dir(&layout.root)?;
    let own = fs::canonicalize(&layout.version_dir).unwrap_or_else(|_| layout.version_dir.clone());
    if target == own {
        return None;
    }
    let app_path = target.join(&layout.app_bundle_name);
    if !app_path.join("Contents").join("MacOS").is_dir() {
        return None;
    }
    Some(PendingUpdate {
        build_id: dir_name(&target),
        app_path,
    })
}

/// Tauri-managed live update state, read by the tray menu.
#[derive(Debug, Default)]
pub struct LiveUpdateState {
    layout: Option<InstallLayout>,
    pending: Mutex<Option<PendingUpdate>>,
    /// Why the last *Restart to Update* could not start; the tray shows it.
    restart_error: Mutex<Option<String>>,
}

impl LiveUpdateState {
    pub fn new(layout: Option<InstallLayout>) -> Self {
        Self {
            layout,
            pending: Mutex::new(None),
            restart_error: Mutex::new(None),
        }
    }

    /// Why the last *Restart to Update* failed, until the next attempt or a new build.
    pub fn restart_error(&self) -> Option<String> {
        self.restart_error
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Records (or clears) the reason the last restart failed.
    pub fn set_restart_error(&self, error: Option<String>) {
        *self
            .restart_error
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = error;
    }

    /// Install layout, or `None` when live update is disabled.
    pub fn layout(&self) -> Option<&InstallLayout> {
        self.layout.as_ref()
    }

    /// The update the tray currently offers, if any.
    pub fn pending(&self) -> Option<PendingUpdate> {
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Stores `next` and returns `true` when it differs from the previous value.
    pub fn replace_pending(&self, next: Option<PendingUpdate>) -> bool {
        let mut guard = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        if *guard == next {
            return false;
        }
        *guard = next;
        // A new build gets a fresh attempt.
        self.set_restart_error(None);
        true
    }
}

fn disabled_by_env() -> bool {
    std::env::var(DISABLE_ENV)
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "0" | "false" | "off" | "no"
            )
        })
        .unwrap_or(false)
}

/// Registers [`LiveUpdateState`] and starts the `current` watcher thread.
///
/// Call after the tray exists. Does nothing beyond logging when the app does not run from a
/// versioned install.
pub fn start(app: &AppHandle) {
    let layout = if disabled_by_env() {
        None
    } else {
        InstallLayout::detect()
    };
    app.manage(LiveUpdateState::new(layout.clone()));

    let Some(layout) = layout else {
        tracing::info!(
            build_id = BUILD_ID,
            "live update disabled (not running from a versioned install)"
        );
        return;
    };
    tracing::info!(
        build_id = BUILD_ID,
        install_root = %layout.root.display(),
        running_build = %layout.running_build(),
        "live update watcher started"
    );

    let handle = app.clone();
    let spawned = std::thread::Builder::new()
        .name("bs-live-update".to_owned())
        .spawn(move || loop {
            poll_once(&handle, &layout);
            std::thread::sleep(POLL_INTERVAL);
        });
    if let Err(err) = spawned {
        tracing::warn!(error = %err, "failed to start live update watcher");
    }
}

fn poll_once(app: &AppHandle, layout: &InstallLayout) {
    let next = check_for_update(layout);
    let state = app.state::<LiveUpdateState>();
    if !state.replace_pending(next.clone()) {
        return;
    }
    match &next {
        Some(update) => tracing::info!(
            new_build = %update.build_id,
            running_build = %layout.running_build(),
            "new build installed; tray offers Restart to Update"
        ),
        None => tracing::info!("current points to the running build again"),
    }
    // Menus are rebuilt on the main thread, like the tray's own menu event handlers do.
    let handle = app.clone();
    if let Err(err) = app.run_on_main_thread(move || crate::tray::refresh_tray(&handle)) {
        tracing::warn!(error = %err, "failed to schedule tray refresh");
    }
}

/// First step of *Restart to Update*: starts the helper that opens the build `current` points
/// to once this process has exited. The caller then stops the running sessions and exits, as
/// Quit does (review-3 U20).
///
/// Re-reads `current` first, so the newest install wins. Returns `Ok(None)` when `current`
/// points to this build again (the tray drops the item), and `Err` with a reason for the user
/// when the helper cannot start; the reason is also kept for the tray. Nothing is stopped in
/// either case.
pub fn prepare_restart(app: &AppHandle) -> std::result::Result<Option<PendingUpdate>, String> {
    let state = app.state::<LiveUpdateState>();
    let Some(layout) = state.layout() else {
        return Err("live update is not available for this install".to_owned());
    };
    let Some(update) = check_for_update(layout) else {
        tracing::info!("restart to update requested, but no other build is current");
        if state.replace_pending(None) {
            crate::tray::refresh_tray(app);
        }
        return Ok(None);
    };

    match spawn_relaunch_helper(Path::new(MACOS_OPEN), &update.app_path, std::process::id()) {
        Ok(()) => {
            tracing::info!(
                new_build = %update.build_id,
                app_path = %update.app_path.display(),
                "relaunch helper started; stopping sessions before the restart"
            );
            state.set_restart_error(None);
            Ok(Some(update))
        }
        Err(err) => {
            tracing::warn!(error = %err, "failed to start relaunch helper");
            let reason = format!("could not start {}: {err}", update.label());
            state.set_restart_error(Some(reason.clone()));
            Err(reason)
        }
    }
}

/// Starts a detached helper that waits for `wait_pid` to exit and then runs
/// `<launcher> -n <app_path>`.
#[cfg(unix)]
pub fn spawn_relaunch_helper(
    launcher: &Path,
    app_path: &Path,
    wait_pid: u32,
) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let status = Command::new("/bin/sh")
        .arg("-c")
        .arg(RELAUNCH_SCRIPT)
        .arg("bs-relaunch")
        .arg(wait_pid.to_string())
        .arg(launcher)
        .arg(app_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "relaunch helper exited with {status}"
        )))
    }
}

/// Relaunching is only supported on Unix.
#[cfg(not(unix))]
pub fn spawn_relaunch_helper(
    _launcher: &Path,
    _app_path: &Path,
    _wait_pid: u32,
) -> std::io::Result<()> {
    Err(std::io::Error::other("relaunch is only supported on Unix"))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::time::Instant;
    use tempfile::TempDir;

    const APP: &str = "Bot Swarm.app";
    const OLD: &str = "0.1.0+aaaaaaa-20261201T100000Z";
    const NEW: &str = "0.1.0+bbbbbbb-dirty-20261201T110000Z";

    fn install_version(root: &Path, build: &str) -> PathBuf {
        let macos = root
            .join(VERSIONS_DIR_NAME)
            .join(build)
            .join(APP)
            .join("Contents")
            .join("MacOS");
        fs::create_dir_all(&macos).unwrap();
        let exe = macos.join("bot-swarm");
        fs::write(&exe, b"").unwrap();
        exe
    }

    /// Repoints `current` the same way `run.sh` does: temp link + rename(2).
    fn point_current(root: &Path, build: &str) {
        let tmp = root.join(".current.tmp");
        let _ = fs::remove_file(&tmp);
        symlink(Path::new(VERSIONS_DIR_NAME).join(build), &tmp).unwrap();
        fs::rename(&tmp, root.join(CURRENT_LINK_NAME)).unwrap();
    }

    fn canonical_root() -> (TempDir, PathBuf) {
        let dir = TempDir::new().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap().join("Bot Swarm");
        fs::create_dir_all(&root).unwrap();
        (dir, root)
    }

    #[test]
    fn parses_build_ids() {
        let id = BuildId::parse(NEW).unwrap();
        assert_eq!(id.version, "0.1.0");
        assert_eq!(id.git_sha, "bbbbbbb");
        assert!(id.dirty);
        assert!(!id.debug);
        assert_eq!(id.timestamp, "20261201T110000Z");
        assert_eq!(id.label(), "0.1.0+bbbbbbb-dirty, 2026-12-01 11:00 UTC");

        let debug = BuildId::parse("0.2.0-beta.1+abc1234-dirty-debug-20270102T030405Z").unwrap();
        assert_eq!(debug.version, "0.2.0-beta.1");
        assert!(debug.dirty && debug.debug);

        let clean = BuildId::parse(OLD).unwrap();
        assert!(!clean.dirty && !clean.debug);
    }

    #[test]
    fn rejects_malformed_build_ids() {
        for raw in [
            "",
            "0.1.0",
            "0.1.0+abc",
            "+abc-20261201T100000Z",
            "0.1.0+-20261201T100000Z",
            "0.1.0+abc-20261201-100000",
            "0.1.0+abc-weird-20261201T100000Z",
            "0.1.0+abc-dirty-dirty-20261201T100000Z",
        ] {
            assert_eq!(BuildId::parse(raw), None, "{raw:?} should not parse");
        }
        assert_eq!(build_label("custom-build"), "custom-build");
    }

    #[test]
    fn embedded_build_id_is_not_empty() {
        assert!(!BUILD_ID.is_empty());
    }

    #[test]
    fn layout_from_versioned_executable() {
        let (_dir, root) = canonical_root();
        let exe = install_version(&root, OLD);
        let layout = InstallLayout::from_executable(&exe).unwrap();
        assert_eq!(layout.root, root);
        assert_eq!(layout.version_dir, root.join(VERSIONS_DIR_NAME).join(OLD));
        assert_eq!(layout.app_bundle_name, APP);
        assert_eq!(layout.running_build(), OLD);
        assert_eq!(layout.current_link(), root.join("current"));
    }

    #[test]
    fn layout_rejects_unversioned_executables() {
        for path in [
            "/repo/target/release/bot-swarm",
            "/repo/target/release/bundle/macos/Bot Swarm.app/Contents/MacOS/bot-swarm",
            "/Applications/Bot Swarm.app/Contents/MacOS/bot-swarm",
            "/x/versions/1/NotABundle/Contents/MacOS/bot-swarm",
            "bot-swarm",
        ] {
            assert_eq!(
                InstallLayout::from_executable(Path::new(path)),
                None,
                "{path}"
            );
        }
    }

    #[test]
    fn update_decision_follows_current_symlink() {
        let (_dir, root) = canonical_root();
        let exe = install_version(&root, OLD);
        install_version(&root, NEW);
        let layout = InstallLayout::from_executable(&exe).unwrap();

        // No `current` yet.
        assert_eq!(check_for_update(&layout), None);

        point_current(&root, OLD);
        assert_eq!(
            resolve_current_version_dir(&root).unwrap(),
            root.join(VERSIONS_DIR_NAME).join(OLD)
        );
        assert_eq!(check_for_update(&layout), None);

        point_current(&root, NEW);
        let update = check_for_update(&layout).unwrap();
        assert_eq!(update.build_id, NEW);
        assert_eq!(
            update.app_path,
            root.join(VERSIONS_DIR_NAME).join(NEW).join(APP)
        );
        assert_eq!(update.label(), "0.1.0+bbbbbbb-dirty, 2026-12-01 11:00 UTC");

        // Rollback to the running build clears the offer.
        point_current(&root, OLD);
        assert_eq!(check_for_update(&layout), None);
    }

    #[test]
    fn update_ignores_dangling_or_incomplete_targets() {
        let (_dir, root) = canonical_root();
        let exe = install_version(&root, OLD);
        let layout = InstallLayout::from_executable(&exe).unwrap();

        point_current(&root, "missing-build");
        assert_eq!(check_for_update(&layout), None);

        fs::create_dir_all(root.join(VERSIONS_DIR_NAME).join("empty-build")).unwrap();
        point_current(&root, "empty-build");
        assert_eq!(check_for_update(&layout), None);
    }

    #[test]
    fn update_detected_when_launched_through_current_path() {
        // Launching `<root>/current/Bot Swarm.app` must still compare against the real dir.
        let (_dir, root) = canonical_root();
        install_version(&root, OLD);
        install_version(&root, NEW);
        point_current(&root, OLD);
        let via_link = root
            .join(CURRENT_LINK_NAME)
            .join(APP)
            .join("Contents/MacOS/bot-swarm");
        let layout = InstallLayout::from_executable(&fs::canonicalize(via_link).unwrap()).unwrap();
        assert_eq!(layout.running_build(), OLD);
        point_current(&root, NEW);
        assert_eq!(check_for_update(&layout).unwrap().build_id, NEW);
    }

    #[test]
    fn a_new_build_clears_the_restart_error() {
        let state = LiveUpdateState::new(None);
        state.set_restart_error(Some("could not start".to_owned()));
        assert_eq!(state.restart_error().as_deref(), Some("could not start"));
        assert!(state.replace_pending(Some(PendingUpdate {
            build_id: NEW.to_owned(),
            app_path: PathBuf::from("/x/Bot Swarm.app"),
        })));
        assert_eq!(state.restart_error(), None);
    }

    #[test]
    fn replace_pending_reports_changes_only() {
        let state = LiveUpdateState::new(None);
        let update = PendingUpdate {
            build_id: NEW.to_owned(),
            app_path: PathBuf::from("/x"),
        };
        assert!(!state.replace_pending(None));
        assert!(state.replace_pending(Some(update.clone())));
        assert!(!state.replace_pending(Some(update.clone())));
        assert_eq!(state.pending(), Some(update));
        assert!(state.replace_pending(None));
        assert_eq!(state.pending(), None);
    }

    #[test]
    fn relaunch_helper_waits_for_pid_before_launching() {
        let dir = TempDir::new().unwrap();
        let marker = dir.path().join("launched.txt");
        let launcher = dir.path().join("fake-open.sh");
        fs::write(
            &launcher,
            format!("#!/bin/sh\necho \"$@\" > '{}'\n", marker.display()),
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)).unwrap();
        }

        let mut waited_on = std::process::Command::new("/bin/sleep")
            .arg("1")
            .spawn()
            .unwrap();
        let app_path = dir.path().join("New Build.app");
        spawn_relaunch_helper(&launcher, &app_path, waited_on.id()).unwrap();

        std::thread::sleep(Duration::from_millis(300));
        assert!(!marker.exists(), "launched before the old process exited");

        waited_on.wait().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !marker.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        let args = fs::read_to_string(&marker).unwrap();
        assert_eq!(args.trim(), format!("-n {}", app_path.display()));
    }
}
