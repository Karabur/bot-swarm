//! Process groups for agent children.
//!
//! Every sandboxed child starts as the leader of its own process group. Killing the group stops
//! the child and every descendant it started (shells, test runners, dev servers), not only the
//! direct child.
//!
//! Live groups are kept in a process-wide registry. At shutdown, [`kill_all_process_groups`]
//! kills what is still running. The registry is also written to a journal file
//! ([`start_process_group_journal`]), so that after a crash or a forced exit the next boot can
//! kill the groups the previous run left behind ([`reap_process_group_journal`]).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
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

/// An opaque value that identifies one process instance: its start time. Two processes that
/// share a pid (after reuse) have different tokens. `None` when the process does not exist or
/// the platform cannot tell.
pub fn process_start_token(pid: u32) -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        let pid = libc::c_int::try_from(pid).ok()?;
        // SAFETY: `proc_bsdinfo` is plain data; all-zero is a valid value.
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = libc::c_int::try_from(std::mem::size_of::<libc::proc_bsdinfo>()).ok()?;
        // SAFETY: the buffer is a valid, writable `proc_bsdinfo` of `size` bytes.
        let written = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                std::ptr::addr_of_mut!(info).cast(),
                size,
            )
        };
        if written != size {
            return None;
        }
        Some(
            info.pbi_start_tvsec
                .saturating_mul(1_000_000)
                .saturating_add(info.pbi_start_tvusec),
        )
    }
    #[cfg(target_os = "linux")]
    {
        // Field 22 of /proc/<pid>/stat is the start time in clock ticks since boot. The command
        // name (field 2) can contain spaces, so count from the last `)`.
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let rest = &stat[stat.rfind(')')? + 1..];
        rest.split_whitespace().nth(19)?.parse().ok()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = pid;
        None
    }
}

/// One process group in the journal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct JournalGroup {
    pgid: u32,
    /// [`process_start_token`] of the group leader at spawn time.
    #[serde(default)]
    leader_start: Option<u64>,
}

/// The process that wrote the journal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct JournalOwner {
    pid: u32,
    #[serde(default)]
    start: Option<u64>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct JournalFile {
    #[serde(default)]
    owner: Option<JournalOwner>,
    #[serde(default)]
    groups: Vec<JournalGroup>,
}

#[derive(Default)]
struct Registry {
    /// Live groups: pgid -> leader start token.
    groups: BTreeMap<u32, Option<u64>>,
    journal: Option<PathBuf>,
}

static REGISTRY: Mutex<Registry> = Mutex::new(Registry {
    groups: BTreeMap::new(),
    journal: None,
});

fn registry() -> std::sync::MutexGuard<'static, Registry> {
    REGISTRY.lock().unwrap_or_else(|p| p.into_inner())
}

fn this_process() -> JournalOwner {
    let pid = std::process::id();
    JournalOwner {
        pid,
        start: process_start_token(pid),
    }
}

impl Registry {
    fn persist(&self) {
        let Some(path) = &self.journal else {
            return;
        };
        let file = JournalFile {
            owner: Some(this_process()),
            groups: self
                .groups
                .iter()
                .map(|(&pgid, &leader_start)| JournalGroup { pgid, leader_start })
                .collect(),
        };
        if let Err(err) = write_journal(path, &file) {
            tracing::debug!(path = %path.display(), error = %err, "could not write the process group journal");
        }
    }
}

fn write_journal(path: &Path, file: &JournalFile) -> std::io::Result<()> {
    use std::io::Write;
    let bytes = serde_json::to_vec(file).map_err(std::io::Error::other)?;
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let stem = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("groups.json");
    let tmp = parent.join(format!(".{stem}.{}.tmp", std::process::id()));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let write_res = (|| -> std::io::Result<()> {
        let mut f = opts.open(&tmp)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

/// Records a live group (the child was spawned with [`spawn_in_own_group`]).
pub fn register_group(pgid: u32) {
    let leader_start = process_start_token(pgid);
    let mut reg = registry();
    reg.groups.insert(pgid, leader_start);
    reg.persist();
}

/// Forgets a group after it was killed or reaped.
pub fn unregister_group(pgid: u32) {
    let mut reg = registry();
    if reg.groups.remove(&pgid).is_some() {
        reg.persist();
    }
}

/// Process groups of agent children that are live in this process.
pub fn live_process_groups() -> Vec<u32> {
    registry().groups.keys().copied().collect()
}

/// Kills every live agent process group of this process and returns how many there were.
/// Call it last on shutdown, after running turns had their chance to stop.
pub fn kill_all_process_groups() -> usize {
    let mut reg = registry();
    let groups: Vec<(u32, Option<u64>)> = reg
        .groups
        .iter()
        .map(|(&pgid, &start)| (pgid, start))
        .collect();
    let mut killed = 0;
    for &(pgid, leader_start) in &groups {
        let leader_now = process_start_token(pgid);
        let ours = match leader_now {
            Some(now) => leader_start == Some(now),
            None => process_group_alive(pgid),
        };
        if ours {
            kill_process_group(pgid);
            killed += 1;
        }
    }
    reg.groups.clear();
    reg.persist();
    if killed > 0 {
        tracing::info!(count = killed, "killed agent process groups at shutdown");
    }
    killed
}

fn journal_owned_by_other_live_process(journal: &Path) -> bool {
    let Ok(bytes) = std::fs::read(journal) else {
        return false;
    };
    let Ok(file) = serde_json::from_slice::<JournalFile>(&bytes) else {
        return false;
    };
    let Some(owner) = file.owner else {
        return false;
    };
    let me = this_process();
    let same_process = owner.pid == me.pid && owner.start == me.start;
    !same_process && owner.start.is_some() && process_start_token(owner.pid) == owner.start
}

/// Kills the process groups that a previous run recorded in `journal` and that are still
/// alive and still that run's. Returns how many groups were killed.
///
/// A group is skipped when the journal's owner is still running (another live instance), or
/// when the group's leader pid now belongs to a different process (the pid was reused).
pub fn reap_process_group_journal(journal: &Path) -> usize {
    let file: JournalFile = match std::fs::read(journal) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(file) => file,
            Err(err) => {
                tracing::warn!(path = %journal.display(), error = %err, "unreadable process group journal");
                return 0;
            }
        },
        Err(_) => return 0,
    };
    if let Some(owner) = file.owner {
        let me = this_process();
        let same_process = owner.pid == me.pid && owner.start == me.start;
        let owner_alive = owner.start.is_some() && process_start_token(owner.pid) == owner.start;
        if same_process || owner_alive {
            tracing::warn!(
                owner_pid = owner.pid,
                "process group journal belongs to a running process; not reaping it"
            );
            return 0;
        }
    }
    let mut killed = 0;
    for group in file.groups {
        let leader_now = process_start_token(group.pgid);
        let ours = match leader_now {
            // The leader still runs: kill only if it is the same process we started.
            Some(now) => group.leader_start == Some(now),
            // The leader exited; descendants left in its group can still be running. A pgid
            // stays reserved while its group has members, so the group is still ours.
            None => process_group_alive(group.pgid),
        };
        if ours {
            kill_process_group(group.pgid);
            killed += 1;
        }
    }
    if killed > 0 {
        tracing::warn!(
            count = killed,
            "killed agent processes left over from the previous run"
        );
    }
    killed
}

/// Reaps the groups the previous run left in `journal` ([`reap_process_group_journal`]), then
/// records this process's live groups there from now on. Returns how many groups were killed.
///
/// If another live instance currently owns `journal`, this process refuses to clobber it.
pub fn start_process_group_journal(journal: &Path) -> usize {
    if journal_owned_by_other_live_process(journal) {
        tracing::warn!(
            path = %journal.display(),
            "process group journal belongs to another live instance; not taking ownership"
        );
        return 0;
    }
    let killed = reap_process_group_journal(journal);
    if let Some(dir) = journal.parent() {
        if let Err(err) = std::fs::create_dir_all(dir) {
            tracing::warn!(path = %dir.display(), error = %err, "could not create the process group journal directory");
        }
    }
    let mut reg = registry();
    reg.journal = Some(journal.to_path_buf());
    reg.persist();
    killed
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use std::time::Duration;

    fn pid_alive(pid: u32) -> bool {
        let Ok(pid) = libc::pid_t::try_from(pid) else {
            return false;
        };
        // SAFETY: signal 0 only checks that the process exists.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    /// Spawns `sleep` as a group leader outside tokio's child tracking and leaves it running,
    /// as a crashed previous run would.
    fn orphan_sleep_group() -> Result<std::process::Child> {
        use std::os::unix::process::CommandExt;
        Ok(std::process::Command::new("/bin/sleep")
            .arg("1000")
            .process_group(0)
            .spawn()?)
    }

    fn wait_dead(child: &mut std::process::Child) -> bool {
        for _ in 0..250 {
            if child.try_wait().ok().flatten().is_some() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    #[test]
    fn start_token_tells_processes_apart() {
        let me = process_start_token(std::process::id());
        assert!(me.is_some());
        assert_eq!(me, process_start_token(std::process::id()));
    }

    #[test]
    fn boot_reaper_kills_groups_left_by_a_dead_owner() -> Result<()> {
        let dir = tempfile::TempDir::new()?;
        let journal = dir.path().join("groups.json");
        let mut leftover = orphan_sleep_group()?;
        let mut reused = orphan_sleep_group()?;
        let file = JournalFile {
            // An owner pid that does not exist any more.
            owner: Some(JournalOwner {
                pid: u32::MAX - 7,
                start: Some(1),
            }),
            groups: vec![
                JournalGroup {
                    pgid: leftover.id(),
                    leader_start: process_start_token(leftover.id()),
                },
                // Same pid, but a different process than the one recorded: not ours.
                JournalGroup {
                    pgid: reused.id(),
                    leader_start: Some(42),
                },
            ],
        };
        write_journal(&journal, &file)?;

        assert_eq!(reap_process_group_journal(&journal), 1);
        assert!(
            wait_dead(&mut leftover),
            "leftover group survived the reaper"
        );
        assert!(pid_alive(reused.id()), "a reused pid was killed");
        reused.kill()?;
        reused.wait()?;
        Ok(())
    }

    #[test]
    fn boot_reaper_leaves_a_live_owner_alone() -> Result<()> {
        let dir = tempfile::TempDir::new()?;
        let journal = dir.path().join("groups.json");
        let mut group = orphan_sleep_group()?;
        let file = JournalFile {
            owner: Some(this_process()),
            groups: vec![JournalGroup {
                pgid: group.id(),
                leader_start: process_start_token(group.id()),
            }],
        };
        write_journal(&journal, &file)?;
        assert_eq!(reap_process_group_journal(&journal), 0);
        assert!(pid_alive(group.id()));
        group.kill()?;
        group.wait()?;
        Ok(())
    }
}
