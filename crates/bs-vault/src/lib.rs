//! Secret storage, Aho-Corasick output scrubbing, HTTP credential proxy, and SUDO_ASKPASS helpers.

pub mod askpass;
pub mod browser_secrets;
pub mod encrypted_file_vault;
pub mod github_tokens;
pub mod http_injector;
pub mod keychain_macos;
pub mod leases;
pub mod scrubber;
pub mod session_gateway;
pub mod socket_filter;
pub mod ssh_agent;
pub mod ssh_agent_proxy;
pub mod ssh_keys;
pub mod store;
pub mod tracked;

pub use askpass::{
    run_askpass_client_from_env, run_askpass_client_with_params, AskpassApprover, AskpassBoxFuture,
    AskpassBroker, AskpassClientRule, ENV_ASKPASS_NONCE, ENV_ASKPASS_SOCK, SUDO_EXECUTABLE,
};
pub use browser_secrets::{
    bootstrap_onepassword_service_account, find_op_binary, generate_strong_password,
    generate_totp_code, normalize_origin_pattern, onepassword_token_vault_key, origin_matches_url,
    validate_onepassword_item_id, validate_onepassword_vault_name, validate_provider_id,
    verify_onepassword_single_vault_whitelist, BrowserSecretDraft, BrowserSecretKind,
    BrowserSecretMeta, BrowserSecretPayload, BrowserSecretProvider, BrowserSecretProviderRegistry,
    BuiltinVaultProvider, OnePasswordConfig, OnePasswordProvider, ProviderFuture,
    SecretProviderCapabilities, SecretProviderStatus, BROWSER_PROFILE_KEY_PREFIX,
    BROWSER_SECRET_VAULT_PREFIX, BUILTIN_BROWSER_PROVIDER_ID, DEFAULT_ONEPASSWORD_VAULT,
    ONEPASSWORD_PROVIDER_KIND, ONEPASSWORD_TOKEN_VAULT_PREFIX,
};
pub use bs_proto::VaultLockState;
pub use encrypted_file_vault::{
    check_passphrase_strength, EncryptedFileVault, MIN_PASSPHRASE_CHARS, SYSTEMD_CRED_KEY_NAME,
    VAULT_FILE_NAME,
};
pub use github_tokens::{
    read_user_gh_token, user_gh_login, GithubTokenStore, USER_GH_LOGIN_SECRET,
};
pub use http_injector::{
    credential_gateway_router, header_map_has_secret_placeholder, CredentialGatewayServer,
    CredentialGatewayState, HttpBoxFuture, HttpByteStream, HttpExchangeTransport,
    OutgoingHttpRequest, RawHttpResponse, RawHttpStreamResponse, ReqwestTransport,
    ResolvedHttpRequest, ScrubbedHttpResponse, StreamingHttpResponse, VaultHttpClient,
    VaultHttpClientConfig, DEFAULT_CONNECT_TIMEOUT, DEFAULT_MAX_RESPONSE_BYTES,
    DEFAULT_READ_TIMEOUT, DEFAULT_REQUEST_TIMEOUT, HEADER_SESSION_AUTH,
};
#[cfg(target_os = "macos")]
pub use keychain_macos::MacOsKeychainStore;
pub use leases::{PerUseApproval, SecretLeaseManager};
pub use scrubber::{
    ChunkScrubber, ScrubbingLineReader, ScrubbingReader, SecretScrubber, MIN_SCRUB_SECRET_LEN,
};
pub use session_gateway::{
    basic_authorization, bearer_authorization, token_authorization, EgressAuthorizer, EgressFuture,
    GatewayRoute, GatewaySecretLeases, SessionGateway, SessionGatewayConfig,
};
pub use socket_filter::{DockerFilterPolicy, SocketFilter, DOCKER_SESSION_LABEL};
pub use ssh_agent::SshAgentBroker;
pub use ssh_agent_proxy::{
    ssh_fingerprint, SshAgentProxy, SshAgentProxyConfig, SshSignAttempt, SshSignAuthorizer,
    SshSignFuture,
};
pub use ssh_keys::{SshKeyInfo, SshKeyScope, SshKeyStore};
pub use store::{
    InMemorySecretStore, SecretMetadata, SecretSinkPolicy, SecretStore, SinkTarget, VaultError,
};
pub use tracked::{ScrubberSource, TrackedSecretStore};
