//! Starts the SSH agent of one CLI turn.

use std::path::Path;
use std::sync::Arc;

use bs_security::SecretRef;

use crate::access::AccessSubject;
use crate::runtime::RuntimeShared;
use crate::session_security::TurnGuard;

/// Starts an agent on `socket` that holds `keys`. Dropping the guard stops it.
pub(crate) fn start(
    shared: &Arc<RuntimeShared>,
    _runtime: &tokio::runtime::Handle,
    socket: &Path,
    keys: &[SecretRef],
    _subject: &AccessSubject,
) -> Result<TurnGuard, String> {
    let Some(store) = &shared.ssh_keys else {
        return Err("SSH keys are not available on this node".to_owned());
    };
    let mut private_keys = Vec::with_capacity(keys.len());
    for key in keys {
        private_keys.push(
            store
                .private_key(&key.name)
                .map_err(|e| format!("Could not read SSH key {}: {e}", key.label))?,
        );
    }
    let agent = bs_vault::SshAgentBroker::start(socket, &private_keys)
        .map_err(|e| format!("Could not start the SSH agent for this turn: {e}"))?;
    Ok(Box::new(agent))
}
