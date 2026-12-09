//! The install of an approved self-update into the versioned install root of `./run.sh`.
//!
//! ```text
//! <install root>/versions/<build id>/Bot Swarm.app
//! <install root>/current -> versions/<build id>
//! ```
//!
//! A version folder is never changed after it is published, and the running app keeps its own
//! folder, so the previous build stays ready for a rollback.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::helper_process::spawn_helper;
pub use crate::helper_process::HelperHost;

/// Folder under the install root with one folder for each build.
pub const VERSIONS_DIR: &str = "versions";
/// Symbolic link under the install root that names the active build.
pub const CURRENT_LINK: &str = "current";

/// The versioned install that the running app belongs to. The desktop app gives it to the
/// self-update service at start; without it, no self-update can be installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostInstall {
    /// Install root (contains `versions/` and `current`).
    pub install_root: PathBuf,
    /// Build ID of the running app (the name of its version folder).
    pub running_build_id: String,
    /// File name of the bundle in each version folder (`Bot Swarm.app`).
    pub app_bundle_name: String,
}

impl HostInstall {
    /// The app bundle of build `build_id`.
    pub fn app_path(&self, build_id: &str) -> PathBuf {
        self.install_root
            .join(VERSIONS_DIR)
            .join(build_id)
            .join(&self.app_bundle_name)
    }
}

/// What the app must do after an install: start the new build, and go back to the previous
/// one if the new build does not report that it is healthy. The same record stays on disk
/// until the next start confirms the result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestartPlan {
    pub request_id: String,
    pub install_root: PathBuf,
    pub new_build_id: String,
    pub new_app: PathBuf,
    pub previous_build_id: String,
    pub previous_app: PathBuf,
    /// File that the new build writes (its build ID) when it has started.
    pub health_marker: PathBuf,
}

/// File that a healthy new build writes: `<Bot Swarm home>/run/self-update-healthy`.
pub fn health_marker(bot_swarm_home: &Path) -> PathBuf {
    bot_swarm_home.join("run").join("self-update-healthy")
}

/// File in the Bot Swarm home with the code-signing identity of the user (one line: the name
/// or the SHA-1 of a certificate in the user's keychain). No file: builds keep their ad-hoc
/// signature. `./run.sh` reads the same file.
pub const SIGN_IDENTITY_FILE: &str = "codesign-identity";

/// Longest time for `codesign`. The first use of the key can ask the user for a password.
const SIGN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// The code-signing identity that the user set, if any.
///
/// An ad-hoc signature is different for every build, so the Keychain treats every update as a
/// new app and asks again for each secret. A build that is signed with one identity keeps
/// the same designated requirement, and "Always Allow" stays valid across updates.
///
/// The file is in the Bot Swarm home, which no Bot can read or write.
pub fn signing_identity(bot_swarm_home: &Path) -> Option<String> {
    let text = std::fs::read_to_string(bot_swarm_home.join(SIGN_IDENTITY_FILE)).ok()?;
    let identity = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('#'))?;
    // `-` means ad-hoc, and a leading `-` would be read as an option.
    (!identity.starts_with('-') && identity.len() <= 256).then(|| identity.to_owned())
}

/// Signs app bundle `app` with `identity`, in place. The entitlements of the build stay.
///
/// Core calls this after the user approved the build, outside the build sandbox: the build
/// never has the key. On an error the bundle keeps the signature that the build made.
pub async fn sign_bundle(app: &Path, identity: &str) -> Result<(), String> {
    let run = |args: Vec<&std::ffi::OsStr>| {
        let mut command = tokio::process::Command::new("/usr/bin/codesign");
        command
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        async move {
            let output = tokio::time::timeout(SIGN_TIMEOUT, command.output())
                .await
                .map_err(|_| "codesign did not return".to_owned())?
                .map_err(|e| format!("codesign did not start: {e}"))?;
            if output.status.success() {
                Ok(())
            } else {
                let stderr = String::from_utf8_lossy(&output.stderr);
                Err(stderr
                    .trim()
                    .lines()
                    .last()
                    .unwrap_or("codesign failed")
                    .to_owned())
            }
        }
    };
    let os = std::ffi::OsStr::new;
    run(vec![
        os("--force"),
        os("--deep"),
        os("--preserve-metadata=entitlements"),
        os("--sign"),
        os(identity),
        app.as_os_str(),
    ])
    .await?;
    run(vec![
        os("--verify"),
        os("--deep"),
        os("--strict"),
        app.as_os_str(),
    ])
    .await
}

/// Whether `build_id` is safe as the name of a version folder.
pub fn is_build_id(build_id: &str) -> bool {
    !build_id.is_empty()
        && build_id.len() <= 96
        && !build_id.starts_with('.')
        && build_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'-'))
}

/// Build ID that `<root>/current` names, if any.
pub fn current_build(install_root: &Path) -> Option<String> {
    let target = std::fs::read_link(install_root.join(CURRENT_LINK)).ok()?;
    target.file_name()?.to_str().map(str::to_owned)
}

/// Moves the built bundle `built_app` to `<root>/versions/<build id>/` and returns its new
/// path. The version appears with one rename, so a half-copied version is never visible.
pub fn install_bundle(
    host: &HostInstall,
    built_app: &Path,
    build_id: &str,
) -> std::io::Result<PathBuf> {
    if !is_build_id(build_id) {
        return Err(std::io::Error::other(format!(
            "`{build_id}` is not a valid build ID"
        )));
    }
    let versions = host.install_root.join(VERSIONS_DIR);
    let dest = versions.join(build_id);
    if dest.exists() {
        return Err(std::io::Error::other(format!(
            "version {build_id} is already installed"
        )));
    }
    std::fs::create_dir_all(&versions)?;
    // The name that `./run.sh` uses, so its cleanup removes a staging folder we leave behind.
    let staging = host
        .install_root
        .join(format!(".staging.{}", std::process::id()));
    if staging.exists() {
        std::fs::remove_dir_all(&staging)?;
    }
    std::fs::create_dir_all(&staging)?;
    let staged_app = staging.join(&host.app_bundle_name);
    let moved = std::fs::rename(built_app, &staged_app).or_else(|_| {
        // Another volume: copy, then delete the source.
        let status = std::process::Command::new("/bin/cp")
            .arg("-R")
            .arg(built_app)
            .arg(&staged_app)
            .status()?;
        if !status.success() {
            return Err(std::io::Error::other("could not copy the app bundle"));
        }
        std::fs::remove_dir_all(built_app)
    });
    let published = moved.and_then(|()| std::fs::rename(&staging, &dest));
    if let Err(err) = published {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(err);
    }
    Ok(dest.join(&host.app_bundle_name))
}

/// Points `<root>/current` at `versions/<build id>` with one rename.
pub fn switch_current(install_root: &Path, build_id: &str) -> std::io::Result<()> {
    if !is_build_id(build_id) || !install_root.join(VERSIONS_DIR).join(build_id).is_dir() {
        return Err(std::io::Error::other(format!(
            "version {build_id} is not installed"
        )));
    }
    let tmp = install_root.join(format!(".current.tmp.{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    std::os::unix::fs::symlink(Path::new(VERSIONS_DIR).join(build_id), &tmp)?;
    // rename(2) replaces the link itself; it does not follow it.
    std::fs::rename(&tmp, install_root.join(CURRENT_LINK)).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// How long the restart helper waits for the new build to report in, in seconds. A build that
/// is alive but slow (it may wait for the user at a Keychain prompt) gets this long.
pub const HEALTH_WAIT_SECS: u32 = 300;
/// How long the new build may take to appear as a process before the helper treats a missing
/// process as "did not start", in seconds.
pub const START_GRACE_SECS: u32 = 20;

/// The restart helper. Arguments: the PID to wait for, the launcher (`open`), the new app,
/// the previous app, the health marker, the new build ID, the install root, the previous
/// build ID, the health wait and the start grace (seconds).
///
/// It waits for the old app to exit and opens the new build. The new build is healthy when
/// it writes its build ID to the marker. When that does not happen in time, or the new build
/// is no longer running after the grace time, the helper stops what is left of the new build,
/// points `current` back at the previous build and opens it.
///
/// [`spawn_restart_helper`] runs it apart from the app, so it outlives the app.
const RESTART_SCRIPT: &str = r#"pid="$1"; launcher="$2"; new_app="$3"; old_app="$4"; marker="$5"
new_build="$6"; root="$7"; old_build="$8"; wait_secs="$9"; grace_secs="${10}"
i=0
while kill -0 "$pid" 2>/dev/null && [ "$i" -lt 3000 ]; do
  sleep 0.2
  i=$((i + 1))
done
rm -f "$marker"
"$launcher" -n "$new_app"
i=0
while [ "$i" -lt "$wait_secs" ]; do
  if [ "$(cat "$marker" 2>/dev/null)" = "$new_build" ]; then
    exit 0
  fi
  if [ "$i" -ge "$grace_secs" ] && ! ps -axo comm= | grep -F -q "$new_app/Contents/MacOS/"; then
    break
  fi
  sleep 1
  i=$((i + 1))
done
ps -axo pid=,comm= | while read -r p c; do
  case "$c" in "$new_app"/*) kill -9 "$p" 2>/dev/null ;; esac
done
tmp="$root/.current.tmp.$$"
rm -f "$tmp"
ln -s "versions/$old_build" "$tmp" &&
  { mv -f -h "$tmp" "$root/current" 2>/dev/null || mv -f -T "$tmp" "$root/current"; }
sleep 1
exec "$launcher" -n "$old_app"
"#;

/// launchd label of the restart helper.
pub const RESTART_HELPER_LABEL: &str = "dev.botswarm.self-update-restart";

/// Starts the restart helper for `plan`. It acts when process `wait_pid` has exited.
/// `launcher` is the program that opens an app bundle (`/usr/bin/open`). The app passes
/// [`HelperHost::Launchd`], so the helper is not its child (see [`crate::helper_process`]).
pub fn spawn_restart_helper(
    plan: &RestartPlan,
    launcher: &Path,
    wait_pid: u32,
    health_wait_secs: u32,
    start_grace_secs: u32,
    host: HelperHost<'_>,
) -> std::io::Result<()> {
    if !is_build_id(&plan.new_build_id) || !is_build_id(&plan.previous_build_id) {
        return Err(std::io::Error::other(
            "the restart plan has an invalid build ID",
        ));
    }
    let wait_pid = wait_pid.to_string();
    let health_wait_secs = health_wait_secs.to_string();
    let start_grace_secs = start_grace_secs.to_string();
    spawn_helper(
        RESTART_SCRIPT,
        "bs-self-update-restart",
        &[
            OsStr::new(&wait_pid),
            launcher.as_os_str(),
            plan.new_app.as_os_str(),
            plan.previous_app.as_os_str(),
            plan.health_marker.as_os_str(),
            OsStr::new(&plan.new_build_id),
            plan.install_root.as_os_str(),
            OsStr::new(&plan.previous_build_id),
            OsStr::new(&health_wait_secs),
            OsStr::new(&start_grace_secs),
        ],
        host,
    )
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    const OLD: &str = "0.1.0+aaaaaaa-20261201T100000Z";
    const NEW: &str = "0.1.0+bbbbbbb-debug-20261201T110000Z";

    fn host(root: &Path) -> HostInstall {
        HostInstall {
            install_root: root.to_path_buf(),
            running_build_id: OLD.to_owned(),
            app_bundle_name: "Bot Swarm.app".to_owned(),
        }
    }

    fn built_app(dir: &Path) -> PathBuf {
        let app = dir.join("out").join("Bot Swarm.app");
        std::fs::create_dir_all(app.join("Contents/MacOS")).expect("dir");
        std::fs::write(app.join("Contents/MacOS/bot-swarm"), "bin").expect("write");
        app
    }

    #[test]
    fn the_signing_identity_is_one_line_of_a_file_and_never_an_option() {
        let tmp = TempDir::new().expect("temp dir");
        let file = tmp.path().join(SIGN_IDENTITY_FILE);
        assert_eq!(signing_identity(tmp.path()), None);
        std::fs::write(
            &file,
            "# my certificate\n\n  Apple Development: me (ABC)  \n",
        )
        .expect("write");
        assert_eq!(
            signing_identity(tmp.path()).as_deref(),
            Some("Apple Development: me (ABC)")
        );
        for off in ["", "\n# nothing\n", "-\n", "--force\n"] {
            std::fs::write(&file, off).expect("write");
            assert_eq!(signing_identity(tmp.path()), None, "{off:?}");
        }
    }

    /// `codesign` output for `args`, or `None` when it fails.
    fn codesign(args: &[&str], app: &Path) -> Option<String> {
        let output = std::process::Command::new("/usr/bin/codesign")
            .args(args)
            .arg(app)
            .output()
            .ok()?;
        output.status.success().then(|| {
            format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )
        })
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn a_bundle_is_signed_again_with_its_entitlements_and_a_bad_identity_changes_nothing() {
        let tmp = TempDir::new().expect("temp dir");
        let app = tmp.path().join("Probe.app");
        std::fs::create_dir_all(app.join("Contents/MacOS")).expect("dir");
        std::fs::copy("/usr/bin/true", app.join("Contents/MacOS/probe")).expect("copy");
        std::fs::write(
            app.join("Contents/Info.plist"),
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\
             <key>CFBundleExecutable</key><string>probe</string>\
             <key>CFBundleIdentifier</key><string>dev.botswarm.test.probe</string>\
             <key>CFBundlePackageType</key><string>APPL</string></dict></plist>\n",
        )
        .expect("plist");
        let entitlements = tmp.path().join("e.plist");
        std::fs::write(
            &entitlements,
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\
             <key>com.apple.security.network.client</key><true/></dict></plist>\n",
        )
        .expect("entitlements");
        // What the build does: an ad-hoc signature with entitlements.
        let entitlements_arg = entitlements.to_string_lossy().into_owned();
        let built = codesign(
            &[
                "--force",
                "--deep",
                "--sign",
                "-",
                "--entitlements",
                &entitlements_arg,
            ],
            &app,
        );
        if built.is_none() {
            eprintln!("skipped: codesign cannot sign here");
            return;
        }

        // An identity that is not in any keychain: an error, and the bundle is still valid.
        let err = sign_bundle(&app, "Bot Swarm Test: no such identity")
            .await
            .expect_err("unknown identity");
        assert!(!err.is_empty());
        assert!(codesign(&["--verify", "--deep", "--strict"], &app).is_some());

        // The ad-hoc identity stands in for a real one: same steps, no key.
        sign_bundle(&app, "-").await.expect("sign again");
        let shown = codesign(&["-d", "--entitlements", "-"], &app).expect("entitlements");
        assert!(
            shown.contains("com.apple.security.network.client"),
            "{shown}"
        );
    }

    #[test]
    fn a_build_is_published_and_current_switches_and_switches_back() {
        let tmp = TempDir::new().expect("temp dir");
        let root = tmp.path().join("install");
        let host = host(&root);
        std::fs::create_dir_all(root.join(VERSIONS_DIR).join(OLD)).expect("dir");
        switch_current(&root, OLD).expect("switch");
        assert_eq!(current_build(&root).as_deref(), Some(OLD));

        let app = built_app(tmp.path());
        let installed = install_bundle(&host, &app, NEW).expect("install");
        assert_eq!(installed, host.app_path(NEW));
        assert!(installed.join("Contents/MacOS/bot-swarm").is_file());
        assert!(!app.exists(), "the bundle was moved, not copied");
        // Installing does not switch.
        assert_eq!(current_build(&root).as_deref(), Some(OLD));

        switch_current(&root, NEW).expect("switch");
        assert_eq!(current_build(&root).as_deref(), Some(NEW));
        // The old version is untouched, so a rollback is one switch.
        switch_current(&root, OLD).expect("switch back");
        assert_eq!(current_build(&root).as_deref(), Some(OLD));
    }

    #[test]
    fn bad_build_ids_and_existing_versions_are_refused() {
        let tmp = TempDir::new().expect("temp dir");
        let root = tmp.path().join("install");
        let host = host(&root);
        let app = built_app(tmp.path());
        for bad in ["", "../x", "a/b", ".hidden", "a b"] {
            assert!(install_bundle(&host, &app, bad).is_err(), "{bad}");
            assert!(switch_current(&root, bad).is_err(), "{bad}");
        }
        assert!(switch_current(&root, NEW).is_err(), "not installed");
        install_bundle(&host, &app, NEW).expect("install");
        let again = built_app(tmp.path());
        assert!(install_bundle(&host, &again, NEW).is_err());
        assert!(again.exists(), "a refused install leaves the bundle");
    }

    /// A launcher that records the bundle it was asked to open, and writes `marker_text` to
    /// the health marker when it opens the new build.
    fn fake_launcher(dir: &Path, marker: &Path, new_build: &str, healthy: bool) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let log = dir.join("launched.log");
        let report = if healthy {
            format!(
                "case \"$2\" in *{new_build}*) printf '%s' '{new_build}' > '{}' ;; esac\n",
                marker.display()
            )
        } else {
            String::new()
        };
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$2\" >> '{}'\n{report}",
            log.display()
        );
        let path = dir.join("fake-open");
        std::fs::write(&path, script).expect("write");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        path
    }

    fn plan_for(root: &Path, host: &HostInstall, marker: &Path) -> RestartPlan {
        RestartPlan {
            request_id: "sup_00000000000000000000000001".to_owned(),
            install_root: root.to_path_buf(),
            new_build_id: NEW.to_owned(),
            new_app: host.app_path(NEW),
            previous_build_id: OLD.to_owned(),
            previous_app: host.app_path(OLD),
            health_marker: marker.to_path_buf(),
        }
    }

    fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !done() {
            assert!(std::time::Instant::now() < deadline, "timed out: {what}");
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }

    /// A PID that has exited, so the helper acts at once.
    fn dead_pid() -> u32 {
        let mut child = std::process::Command::new("/usr/bin/true")
            .spawn()
            .expect("spawn");
        let pid = child.id();
        child.wait().expect("wait");
        pid
    }

    fn two_versions(tmp: &Path) -> (PathBuf, HostInstall) {
        let root = std::fs::canonicalize(tmp)
            .expect("canonical")
            .join("install");
        let host = host(&root);
        for build in [OLD, NEW] {
            std::fs::create_dir_all(host.app_path(build).join("Contents/MacOS")).expect("dir");
        }
        switch_current(&root, NEW).expect("switch");
        (root, host)
    }

    #[test]
    fn the_restart_helper_keeps_a_build_that_reports_healthy() {
        let tmp = TempDir::new().expect("temp dir");
        let (root, host) = two_versions(tmp.path());
        let marker = root.join("healthy");
        let launcher = fake_launcher(&root, &marker, NEW, true);
        let plan = plan_for(&root, &host, &marker);
        spawn_restart_helper(&plan, &launcher, dead_pid(), 10, 5, HelperHost::Child)
            .expect("helper");
        wait_for("the new build is opened", || marker.is_file());
        // Give the helper time to see the marker and end.
        std::thread::sleep(std::time::Duration::from_millis(1500));
        assert_eq!(current_build(&root).as_deref(), Some(NEW));
        let launched = std::fs::read_to_string(root.join("launched.log")).expect("log");
        assert_eq!(launched.lines().count(), 1, "only the new build was opened");
        assert!(launched.contains(NEW));
    }

    #[test]
    fn the_restart_helper_goes_back_when_the_new_build_does_not_start() {
        let tmp = TempDir::new().expect("temp dir");
        let (root, host) = two_versions(tmp.path());
        let marker = root.join("healthy");
        // A marker of an older update must not count for this one.
        std::fs::write(&marker, NEW).expect("stale marker");
        let launcher = fake_launcher(&root, &marker, NEW, false);
        let plan = plan_for(&root, &host, &marker);
        // No process of the new build exists, so the helper gives up after the grace time.
        spawn_restart_helper(&plan, &launcher, dead_pid(), 60, 1, HelperHost::Child)
            .expect("helper");
        wait_for("current points back at the previous build", || {
            current_build(&root).as_deref() == Some(OLD)
        });
        wait_for("the previous build is opened", || {
            std::fs::read_to_string(root.join("launched.log"))
                .is_ok_and(|log| log.lines().count() == 2 && log.contains(OLD))
        });
    }

    #[test]
    fn the_restart_helper_refuses_a_bad_build_id() {
        let tmp = TempDir::new().expect("temp dir");
        let (root, host) = two_versions(tmp.path());
        let mut plan = plan_for(&root, &host, &root.join("healthy"));
        plan.previous_build_id = "../../x".to_owned();
        assert!(spawn_restart_helper(
            &plan,
            Path::new("/usr/bin/true"),
            1,
            1,
            1,
            HelperHost::Child
        )
        .is_err());
    }
}
