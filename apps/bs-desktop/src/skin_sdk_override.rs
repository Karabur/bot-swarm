//! The Skin SDK build that a Bot applied with `skin.apply` (`<home>/skin-sdk/`).
//!
//! The SDK talks to the IPC commands of the app build that it was made for. A new app build
//! brings its own SDK, so a Bot's SDK build lives only as long as the app build that ran when
//! it was applied. The folder gets a stamp with that build ID; at start-up a different build
//! removes the folder. The change itself ships with the next app build, from the repository.

use bs_storage::AppPaths;
use std::fs;

use crate::live_update::BUILD_ID;

/// File in the SDK folder that holds the app build ID it was applied under.
pub const STAMP_FILE: &str = ".bot-swarm-build-id";

/// Records the running build in an applied SDK folder that has no stamp yet.
pub fn stamp(paths: &AppPaths) {
    let dir = paths.skin_sdk_override_dir();
    let stamp = dir.join(STAMP_FILE);
    if dir.is_dir() && !stamp.exists() {
        if let Err(err) = fs::write(&stamp, BUILD_ID) {
            tracing::warn!(error = %err, "could not stamp the applied Skin SDK");
        }
    }
}

/// At start-up: removes an applied SDK made under another app build, and stamps one made under
/// this build that has no stamp yet. Returns `true` when it removed the folder.
pub fn drop_if_stale(paths: &AppPaths) -> bool {
    let dir = paths.skin_sdk_override_dir();
    if !dir.is_dir() {
        return false;
    }
    match fs::read_to_string(dir.join(STAMP_FILE)) {
        Ok(build) if build.trim() != BUILD_ID => {
            tracing::info!(applied_under = %build.trim(), "the app build changed: removing the Skin SDK a Bot applied");
            remove(paths)
        }
        Ok(_) => false,
        Err(_) => {
            stamp(paths);
            false
        }
    }
}

/// Removes the applied SDK, so `skin://sdk/` serves the SDK of the app again. Returns `true`
/// when there was one.
pub fn remove(paths: &AppPaths) -> bool {
    let dir = paths.skin_sdk_override_dir();
    if !dir.exists() {
        return false;
    }
    match fs::remove_dir_all(&dir) {
        Ok(()) => true,
        Err(err) => {
            tracing::warn!(error = %err, "could not remove the applied Skin SDK");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn a_stamp_of_another_build_removes_the_sdk() {
        let tmp = TempDir::new().expect("tmp");
        let paths = AppPaths::new(tmp.path());
        let dir = paths.skin_sdk_override_dir();
        fs::create_dir_all(&dir).expect("dir");
        fs::write(dir.join("index.js"), "").expect("file");

        // No stamp: this build stamps it and keeps it.
        assert!(!drop_if_stale(&paths));
        assert_eq!(
            fs::read_to_string(dir.join(STAMP_FILE)).expect("stamp"),
            BUILD_ID
        );
        assert!(!drop_if_stale(&paths));
        assert!(dir.is_dir());

        // Another build: removed.
        fs::write(dir.join(STAMP_FILE), "0.0.1+other").expect("stamp");
        assert!(drop_if_stale(&paths));
        assert!(!dir.exists());
    }
}
