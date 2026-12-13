//! The `self-dev` extension: the Bot may ask Core to build and install a change to Bot Swarm.
//!
//! The extension opens no path, no host and no secret. It does two things:
//!
//! - It tells the agent how a self-update works (the preamble).
//! - It marks the session: Core offers the `self_update.*` tools only to a session where this
//!   extension is active.
//!
//! The dangerous steps (build, install, restart) are not the agent's. Core runs them from a
//! fixed pipeline, and only after the user approves the exact commit in the trusted approval
//! window.
//!
//! It is **off by default**, and it applies only in a checkout of the Bot Swarm repository.

use crate::contract::{
    Applicability, Contribution, ExtensionError, ExtensionHost, ExtensionManifest,
    SandboxExtension, SessionSecurityContext, UserNotice,
};

/// Identifier of the built-in self-dev extension.
pub const SELF_DEV_EXTENSION_ID: &str = "bundled.sandbox.self-dev";

/// The toolchain extension. The Bot needs `cargo` and `node` to check a change before it asks
/// for a self-update. An extension depends on the contract only, so the identifier is repeated
/// here; a test in this module keeps the two equal.
const TOOLCHAIN_ID: &str = "bundled.sandbox.toolchain";

/// A file that only a Bot Swarm checkout has: the script that the self-update pipeline runs.
pub const SELF_DEV_REPO_MARKER: &str = "apps/bs-desktop/scripts/package-macos.sh";

/// What the agent is told when the extension is active.
const PREAMBLE: &str = "Self-update: you work on the source code of Bot Swarm, the app that runs \
you. You cannot build, install or restart the app yourself. To ship a change: (1) work in a task \
session with an isolated worktree (`session.spawn_task` with `isolate_worktree: true`); (2) make \
the change, run the checks, and commit it on the task branch; (3) call `self_update.request` \
with a short summary. Core then builds that exact commit in its own sandbox and asks the user to \
approve the diff against the running build. Poll `self_update.status` until the build ends. If \
the build fails, fix it, commit, and request again. After the request waits for approval, end \
your turn and tell the user. Never weaken a test or a security guard to make a build pass. \
A change to a plugin package does not need a self-update: use `app.request_change`. A change to \
a built-in skin or the Skin SDK ships only through a self-update.";

/// The built-in self-dev extension.
#[derive(Debug, Clone)]
pub struct SelfDevExtension {
    manifest: ExtensionManifest,
}

impl Default for SelfDevExtension {
    fn default() -> Self {
        Self::new()
    }
}

impl SelfDevExtension {
    /// Creates the extension with its fixed manifest.
    pub fn new() -> Self {
        Self {
            manifest: ExtensionManifest {
                id: SELF_DEV_EXTENSION_ID.to_owned(),
                version: "1.0.0".to_owned(),
                description: "Lets the Bot ask for a self-update of Bot Swarm. Core builds the \
                              Bot's commit and installs it only after you approve the diff."
                    .to_owned(),
                uses: vec![TOOLCHAIN_ID.to_owned()],
                // It opens nothing: the ceiling is empty.
                ceiling: Default::default(),
                // It lets a Bot propose changes to the app itself, so the user switches it on.
                default_enabled: false,
            },
        }
    }
}

impl SandboxExtension for SelfDevExtension {
    fn manifest(&self) -> &ExtensionManifest {
        &self.manifest
    }

    fn detect(&self, ctx: &SessionSecurityContext, host: &dyn ExtensionHost) -> Applicability {
        if host.is_file(&ctx.workspace_root.join(SELF_DEV_REPO_MARKER)) {
            Applicability::Applies
        } else {
            Applicability::NotApplicable(
                "the workspace is not a checkout of the Bot Swarm repository".to_owned(),
            )
        }
    }

    fn prepare(
        &self,
        _ctx: &SessionSecurityContext,
        _host: &dyn ExtensionHost,
    ) -> Result<Contribution, ExtensionError> {
        Ok(Contribution {
            notices: vec![UserNotice {
                text: "This Bot can ask for a self-update of Bot Swarm. Nothing is installed \
                       until you approve the diff in the approval panel of the chat."
                    .to_owned(),
            }],
            preamble: Some(PREAMBLE.to_owned()),
            ..Contribution::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use bs_proto::{SessionId, SessionKind};
    use tempfile::TempDir;

    use super::*;
    use crate::contract::NetworkMode;
    use crate::extensions::toolchain::TOOLCHAIN_EXTENSION_ID;
    use crate::settings::SecuritySettings;

    struct FsHost;

    impl ExtensionHost for FsHost {
        fn find_host_binary(&self, _name: &str) -> Option<PathBuf> {
            None
        }
        fn developer_dir(&self) -> Option<PathBuf> {
            None
        }
        fn is_dir(&self, path: &Path) -> bool {
            path.is_dir()
        }
        fn is_file(&self, path: &Path) -> bool {
            path.is_file()
        }
        fn host_env(&self, _name: &str) -> Option<String> {
            None
        }
        fn git_common_dir(&self, _workspace: &Path) -> Option<PathBuf> {
            None
        }
    }

    fn ctx(workspace: &Path) -> SessionSecurityContext {
        SessionSecurityContext {
            session_id: SessionId::new("sess_selfdev"),
            session_kind: SessionKind::Task,
            bot_id: None,
            bot_name: None,
            project_id: None,
            workspace_root: workspace.to_path_buf(),
            trusted_git_common_dir: None,
            session_dir: workspace.join(".session"),
            session_tmp: workspace.join(".tmp"),
            socket_dir: workspace.join(".sockets"),
            network: NetworkMode::default(),
            gateway: None,
            enabled_extensions: Default::default(),
            extension_grants: Default::default(),
        }
    }

    #[test]
    fn it_is_off_by_default_and_needs_the_toolchain() {
        let extension = SelfDevExtension::new();
        let manifest = extension.manifest();
        assert!(!manifest.default_enabled);
        assert_eq!(TOOLCHAIN_ID, TOOLCHAIN_EXTENSION_ID);
        assert_eq!(manifest.uses, vec![TOOLCHAIN_EXTENSION_ID.to_owned()]);
        let settings = SecuritySettings::default();
        assert!(!settings.extension_enabled(SELF_DEV_EXTENSION_ID, false, Some("bot_main"), None));
    }

    #[test]
    fn it_applies_only_in_a_bot_swarm_checkout() {
        let tmp = TempDir::new().expect("temp dir");
        let extension = SelfDevExtension::new();
        let other = tmp.path().join("other");
        std::fs::create_dir_all(&other).expect("dir");
        assert!(matches!(
            extension.detect(&ctx(&other), &FsHost),
            Applicability::NotApplicable(_)
        ));

        let repo = tmp.path().join("repo");
        let marker = repo.join(SELF_DEV_REPO_MARKER);
        std::fs::create_dir_all(marker.parent().expect("parent")).expect("dir");
        std::fs::write(&marker, "#!/bin/sh\n").expect("marker");
        assert!(matches!(
            extension.detect(&ctx(&repo), &FsHost),
            Applicability::Applies
        ));
    }

    #[test]
    fn it_opens_nothing() {
        let tmp = TempDir::new().expect("temp dir");
        let extension = SelfDevExtension::new();
        let contribution = extension
            .prepare(&ctx(tmp.path()), &FsHost)
            .expect("prepare");
        assert!(contribution.fs.is_empty());
        assert!(contribution.env.is_empty());
        assert!(contribution.network.is_empty());
        assert!(contribution.brokers.is_empty());
        assert!(contribution.http_routes.is_empty());
        assert!(contribution.unix_sockets.is_empty());
        let preamble = contribution.preamble.expect("preamble");
        assert!(preamble.contains("self_update.request"));
        assert!(preamble.contains("isolate_worktree"));
    }
}
