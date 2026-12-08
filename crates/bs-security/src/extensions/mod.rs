//! Built-in sandbox extensions. Each module is self-contained: it depends on the
//! [`crate::contract`] only, never on another extension's code.

pub mod docker;
pub mod gh;
pub mod git;
pub mod self_dev;
pub mod ssh;
pub mod toolchain;

use std::sync::Arc;

use crate::contract::SandboxExtension;

/// The extensions shipped with Bot Swarm, in the order they run.
pub fn builtin() -> Vec<Arc<dyn SandboxExtension>> {
    vec![
        Arc::new(git::GitExtension::new()),
        Arc::new(ssh::SshExtension::new()),
        Arc::new(gh::GhExtension::new()),
        // Off by default. Per-user Docker installs keep their socket under the home directory.
        Arc::new(docker::DockerExtension::new(
            std::env::var_os("HOME")
                .map(std::path::PathBuf::from)
                .as_deref(),
        )),
        // Off by default. Opens the host's Rust and Node toolchains read-only.
        Arc::new(toolchain::ToolchainExtension::new()),
        // Off by default. Opens nothing; lets the Bot ask Core for a self-update. It comes
        // after the toolchain extension, which it needs.
        Arc::new(self_dev::SelfDevExtension::new()),
    ]
}
