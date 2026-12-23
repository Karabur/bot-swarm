//! OS-sandboxed headless Chromium runtime, `--remote-debugging-pipe` CDP broker, SSRF-guarded
//! egress proxy, encrypted profile envelope, and temporary user handover (`Plan 13`).

pub mod cdp_pipe;
pub mod envelope;
pub mod error;
pub mod manager;
pub mod netns_bridge;
pub mod proxy;
pub mod runtime;
pub mod sandbox;

pub use cdp_pipe::{CdpEvent, CdpPipeClient};
pub use envelope::ProfileEnvelope;
pub use error::{BrowserError, Result};
pub use manager::{
    BrowserAction, BrowserCaller, BrowserLiveFrame, BrowserLiveState, BrowserLiveTab,
    BrowserManager, PageSnapshot, SnapshotNode, TabControlOwner, TabSummary, TakeoverFrame,
    TakeoverInput, TakeoverResolution, MAX_BROWSER_UPLOAD_BYTES,
};
pub use netns_bridge::{
    run_browser_proxy_bridge_from_args, LoopbackToUdsRelay, NETNS_PROXY_URL_PLACEHOLDER,
};
pub use proxy::{
    is_private_or_special_ip, validate_navigation_url, BrowserEgressProxy, BrowserProxyConfig,
};
pub use runtime::{
    hardened_chromium_args, managed_chromium_policy_json, BrowserRuntime, BROWSER_BINARY_ENV,
};
#[cfg(target_os = "macos")]
pub use sandbox::generate_browser_seatbelt_profile;
pub use sandbox::{
    build_browser_sandbox_command, generate_linux_bwrap_args, BrowserSandboxCommand,
    BrowserSandboxInput,
};
