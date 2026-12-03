//! Process groups for agent children.
//!
//! Every sandboxed child starts as the leader of its own process group. Killing the group stops
//! the child and every descendant it started (shells, test runners, dev servers), not only the
//! direct child.

use tokio::process::Command;

/// Makes the child of `cmd` the leader of a new process group (its pgid is its pid).
pub fn spawn_in_own_group(cmd: &mut Command) {
    #[cfg(unix)]
    cmd.process_group(0);
    #[cfg(not(unix))]
    let _ = cmd;
}

/// Sends `SIGKILL` to every process in the group `pgid`. A group that is already gone is not an
/// error.
pub fn kill_process_group(pgid: u32) {
    #[cfg(unix)]
    {
        let Ok(pgid) = libc::pid_t::try_from(pgid) else {
            return;
        };
        // pgid 0 or 1 would mean "our own group" or init; never signal those.
        if pgid <= 1 {
            return;
        }
        // SAFETY: killpg only sends a signal; it has no memory-safety preconditions.
        let rc = unsafe { libc::killpg(pgid, libc::SIGKILL) };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::ESRCH) {
                tracing::debug!(pgid, error = %err, "could not kill process group");
            }
        }
    }
    #[cfg(not(unix))]
    let _ = pgid;
}

/// `true` while at least one process of the group `pgid` exists (and can be signalled by us).
pub fn process_group_alive(pgid: u32) -> bool {
    #[cfg(unix)]
    {
        let Ok(pgid) = libc::pid_t::try_from(pgid) else {
            return false;
        };
        if pgid <= 1 {
            return false;
        }
        // SAFETY: signal 0 only checks that the group exists and that we may signal it.
        unsafe { libc::killpg(pgid, 0) == 0 }
    }
    #[cfg(not(unix))]
    {
        let _ = pgid;
        false
    }
}
