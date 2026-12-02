//! Built-in sandbox extensions. Each module is self-contained: it depends on the
//! [`crate::contract`] only, never on another extension's code.

pub mod gh;
pub mod git;
pub mod ssh;

use std::sync::Arc;

use crate::contract::SandboxExtension;

/// The extensions shipped with Bot Swarm, in the order they run.
pub fn builtin() -> Vec<Arc<dyn SandboxExtension>> {
    vec![
        Arc::new(git::GitExtension::new()),
        Arc::new(ssh::SshExtension::new()),
        Arc::new(gh::GhExtension::new()),
    ]
}
