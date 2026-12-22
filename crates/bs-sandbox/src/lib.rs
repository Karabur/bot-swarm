//! OS kernel sandboxing (`nono` / macOS Seatbelt / Landlock) and git worktree management.

pub mod host_git;
pub mod nono_runner;
pub mod policy;
pub mod process_group;
pub mod test_runner;
pub mod worktree;

pub use host_git::{host_git_output, unsafe_repo_config_keys, HostGitError, HOST_GIT_HARDENING};
pub use nono_runner::{
    build_bwrap_args, build_nono_cli_args, build_nono_profile, canonicalize_best_effort,
    default_nono_profile_dir, generate_landlock_ruleset_spec, generate_seatbelt_profile,
    is_nested_seatbelt_eperm, KernelSandboxBackend, KernelSandboxRunner, LandlockRulesetSpec,
    LinuxLandlockDriver, LinuxLandlockProfile, NonoRunProfile, SandboxInvocation,
    LINUX_LANDLOCK_ABI_VERSION, LINUX_SESSION_TMP_PATTERN, LINUX_SYSTEM_RO_PATHS,
    NONO_BASE_PROFILE, SANDBOX_BACKEND_ENV,
};
pub use policy::{
    new_sandbox_run_id, BackendCapabilities, BoxFuture, HostServices, NoopScrubber, SandboxError,
    SandboxRunner, SandboxSpec, SandboxedChild, SandboxedOutput, ScrubbedReader, StreamScrubber,
    TextScrubber,
};
pub use process_group::{
    kill_all_process_groups, kill_process_group, live_process_groups, process_group_alive,
    process_start_token, reap_process_group_journal, register_group, spawn_in_own_group,
    start_process_group_journal, unregister_group,
};
pub use test_runner::DirectUnsandboxedTestRunner;
pub use worktree::{MergeOutcome, TaskWorktree, WorktreeError, WorktreeManager, WorktreeSummary};
