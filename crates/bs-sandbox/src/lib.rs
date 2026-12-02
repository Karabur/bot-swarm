//! OS sandboxing (`nono` / macOS Seatbelt / fallback POSIX user runner) and git worktree management.

pub mod fallback_user_runner;
pub mod nono_runner;
pub mod policy;
pub mod selection;
pub mod worktree;

pub use fallback_user_runner::{
    DirectUnsandboxedTestRunner, SeparateUserFallbackRunner, DEFAULT_SUDO_PATH,
};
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
    SandboxRunner, SandboxSpec, SandboxedChild, SandboxedOutput, ScrubbedReader, TextScrubber,
};
pub use selection::{
    select_sandbox_runner, select_sandbox_runner_with, SelectedSandbox, SANDBOX_USER_ENV,
    SEPARATE_USER_BACKEND,
};
pub use worktree::{
    MergeOutcome, TaskWorktree, WorktreeError, WorktreeManager, WorktreeSummary, HOST_GIT_HARDENING,
};
