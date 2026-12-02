# Phase 2: Keychain Vault, Secret Placeholders, Output Scrubber, `nono` Sandbox, & Git Worktrees

> **Pre-Read Required:** [`00-workspace-and-conventions.md`](./00-workspace-and-conventions.md)
> **Milestone:** `v1.0-mac` (Security & Isolation Foundation)
> **Satisfies:** `SEC-U2`, `SEC-U3`, `SEC-S1`, `SEC-S2`, `FR-S13` (worktrees), `RES-2` (`nono` spike).

> **Status (2026-12-02).** All six tasks are wired into both apps, with these differences from the text below:
> - **T2.1.** Bot secret metadata (sink policy) is in `state.db` (`vault_secrets`, migration 005). Bot secret values are in the store under `bot.<name>`; provider API keys keep their provider names. The Keychain store lists its items through the Security framework, so names written by an earlier app run are listed too. Leases end when the turn ends (`LeaseRevoker`).
> - **T2.2.** Both apps use one `TrackedSecretStore`. Its scrubber is rebuilt after every write and after an unseal, so secrets added while the app runs are scrubbed too. `VaultHttpClient` reads the scrubber on every request.
> - **T2.3.** There is no second gateway. Bot secrets go through the Phase 10 session gateway (`/<token>/https/<host>/…`). It replaces `{{BS_SECRET:…}}` in headers and the query string, refuses other hosts with 403, and scrubs the answer. `CredentialGatewayServer` stays a library part.
> - **T2.4.** Not usable for sandboxed agents. Seatbelt refuses to start a setuid program (`sudo`) even with `(allow default)`, and Landlock sets `no_new_privs`. The askpass broker stays a library part. Secrets with `require_per_use_approval` are not given to CLI sessions yet.
> - **T2.5.** The separate-user fallback was removed (decided 2026-12-02): the kernel sandbox is the only guard, and a host without one fails closed. On a headless server the whole daemon runs as a dedicated system user instead (`install-service --run-as <user>`), which gives the Unix-permission wall without per-turn `sudo`.
> - **T2.6.** The desktop app rebuilds a task worktree from the saved session branch, like the headless daemon.

---

## Task `T2.1`: `SecretStore` Trait, macOS Keychain Backend, & Ephemeral Lease Manager (`crates/bs-vault`)

- **Depends On:** `T1.2`
- **Files to Create:**
  - `crates/bs-vault/src/store.rs`
  - `crates/bs-vault/src/keychain_macos.rs`
  - `crates/bs-vault/src/leases.rs`
  - `crates/bs-vault/src/lib.rs`
- **Implementation Details (`SEC-U3`):**
  1. **`SecretMetadata` & `SecretSinkPolicy` (`store.rs`):**
     - Each stored secret has `name: String` (e.g., `"stripe_prod"`, `"linear_token"`, `"sudo_default"`), `allowed_domains: Vec<String>` (e.g., `["api.stripe.com"]`), `allow_sudo_askpass: bool`, `allow_ssh_key: bool`, `require_per_use_approval: bool`.
     - Metadata (never raw secret bytes!) is persisted in SQLite or `vault_meta.json`; raw secret value (`zeroize::Zeroizing<String>`) lives strictly inside `SecretStore`.
  2. **Backends:**
     - `InMemorySecretStore`: thread-safe `RwLock<HashMap<String, Zeroizing<String>>>` used by all automated `cargo test` suites.
     - `MacOsKeychainStore` (`#[cfg(target_os = "macos")]` via `keyring` crate, service name `"dev.botswarm.vault"`): stores/retrieves secret strings in macOS Login Keychain.
  3. **`SecretLeaseManager` (`leases.rs`):**
     - `mint_lease(session_id: &SessionId, secret_name: &str, ttl: Duration) -> Result<SecretLeaseId>` generates `{{BS_SECRET:<secret_name>:<12_hex_random>}}`.
     - `resolve_for_sink(lease_token: &str, session_id: &SessionId, sink: &SinkTarget) -> Result<Zeroizing<String>, SecretPolicyError>`:
       - Verifies lease exists, belongs to `session_id`, has not expired, AND `sink` matches `SecretSinkPolicy` (e.g. `SinkTarget::HttpsDomain("api.stripe.com")` must match `allowed_domains`—rejecting `"evil.com"` with `SecretPolicyError::DomainNotAllowed`!).
     - `revoke_session_leases(session_id: &SessionId)` cleans up all leases when a session ends.
- **Verification:**
  - Unit tests (`InMemorySecretStore`): mint lease -> `resolve_for_sink` succeeds for `api.stripe.com` -> fails with `DomainNotAllowed` for `evil.com` -> fails for wrong `SessionId` -> fails after `revoke_session_leases`.
  - Add `#[ignore = "requires interactive macOS keychain"]` integration test for `MacOsKeychainStore`.
  - `cargo test -p bs-vault`

---

## Task `T2.2`: Aho-Corasick Streaming Secret Scrubber (`crates/bs-vault`)

- **Depends On:** `T2.1`
- **Files to Create:**
  - `crates/bs-vault/src/scrubber.rs`
- **Implementation Details (`SEC-S1`):**
  - Dependencies: `aho-corasick`, `base64`, `urlencoding`, `zeroize`.
  - Build `SecretScrubber` initialized from active secret values (`len >= 6` chars to avoid redacting trivial short strings unless marked strict):
    - Automatically indexes 3 variants per secret: (1) raw plaintext, (2) standard Base64-encoded form, (3) URL-percent-encoded form, mapping all to `<REDACTED:{secret_name}>`.
  - Implement **both**:
    1. `scrub_str(&self, input: &str) -> String` (for JSON tool results, logs, and upstream PR diffs).
    2. `ScrubbingLineReader<R: tokio::io::AsyncBufRead + Unpin>` (for live child `stdout`/`stderr` streams—buffering across chunk boundaries with a sliding overlap window of `max_pattern_len` bytes so a secret split across two `read()` chunks is **still** caught and redacted!).
- **Verification:**
  - Unit test: feed raw secret, Base64-encoded secret, URL-encoded secret, AND a secret split across two 8-byte `AsyncRead` chunks -> assert 0 occurrences of raw/encoded secret survive in output!
  - `cargo test -p bs-vault`

---

## Task `T2.3`: Localhost Credential-Injecting HTTP Proxy & Client (`crates/bs-vault`)

- **Depends On:** `T2.1`, `T2.2`
- **Files to Create:**
  - `crates/bs-vault/src/http_injector.rs`
- **Implementation Details (`SEC-U3`, `SEC-S1`):**
  - Provide two safe HTTP secret-injection mechanisms so neither Rust/QuickJS HTTP calls nor CLI `curl` calls ever need raw keys in `argv`:
    1. **`VaultHttpClient` (Rust `reqwest` wrapper for Core, Context Connectors, & QuickJS `fetch`):**
       - Scans outgoing request headers and query/body strings for `{{BS_SECRET:...}}` tokens.
       - Extracts target URL's HTTPS host, calls `lease_manager.resolve_for_sink(token, session_id, SinkTarget::HttpsDomain(host))`, substitutes the real secret in memory right before TLS write, and runs `SecretScrubber` on response error bodies/logs.
    2. **Ephemeral Session Credential Gateway (`127.0.0.1:<ephemeral_port>` via `hyper` / `axum`):**
       - CLI sessions (`curl`, scripts) can call `http://127.0.0.1:<port>/proxy/https/api.stripe.com/v1/charges` with `-H "Authorization: Bearer {{BS_SECRET:stripe:8f2a1c}}"` (and `X-BS-Session: <ephemeral_session_auth>`).
       - The local gateway validates `X-BS-Session`, verifies `api.stripe.com` against `SecretSinkPolicy::allowed_domains` via `resolve_for_sink`, forwards over real TLS to `https://api.stripe.com/v1/charges` with the real secret injected, and scrubs any echoed secret on return!
       - **Crucial:** `ps aux` on the host only ever shows `{{BS_SECRET:stripe:8f2a1c}}`, never the real API key!
- **Verification:**
  - Integration test spinning up a local mock target server + `CredentialGateway`:
    - Request via gateway to allowed host receives real injected `Bearer sk_live_test123`.
    - Request via gateway to disallowed host returns `403 Forbidden` and **never** sends the secret over the wire.
  - `cargo test -p bs-vault`

---

## Task `T2.4`: `SUDO_ASKPASS` Helper & Protected FD Secret Pipe (`crates/bs-vault`)

- **Depends On:** `T2.1`
- **Files to Create:**
  - `crates/bs-vault/src/askpass.rs`
- **Implementation Details (`SEC-U3`, `SEC-S1`):**
  - **Never** allow `echo <password> | sudo -S`.
  - Implement a tiny Unix domain socket listener (`~/.bot-swarm/run/askpass-<nonce>.sock`, permissions `0600`) in Rust Core + a minimal compiled helper mode on the main binary (`bot-swarm internal-askpass`):
    - When a session runs an approved `sudo -A <cmd>` with `SUDO_ASKPASS=/path/to/bot-swarm-askpass` and `BS_ASKPASS_SOCK=<sock_path>`:
    - `sudo` invokes the askpass helper -> helper connects to `BS_ASKPASS_SOCK` -> Core triggers the `ApprovalCallback` (in tests: mock approver; in Phase 6: native Core dialog / macOS TouchID) -> if approved, Core writes the password over the `0600` Unix socket -> helper prints to `sudo`'s pipe and zeroes memory immediately.
- **Verification:**
  - Integration test using a mock `askpass` consumer script verifying: (a) approved request receives secret via stdout pipe with zero secret in `argv` or env vars, (b) rejected request exits non-zero and yields empty stdout.
  - `cargo test -p bs-vault`

---

## Task `T2.5`: `nono` Kernel Sandbox Spike & `SandboxRunner` Wrapper (`crates/bs-sandbox`)

- **Depends On:** `T1.4`, `T1.6`, `T2.2`
- **Files to Create:**
  - `crates/bs-sandbox/src/policy.rs`
  - `crates/bs-sandbox/src/nono_runner.rs`
  - `crates/bs-sandbox/src/fallback_user_runner.rs`
  - `crates/bs-sandbox/src/lib.rs`
  - `docs/plan/spikes/res-2-nono-report.md` (record findings of the macOS `nono` spike)
- **Implementation Details (`SEC-U2`, `SEC-S2`, `RES-2`):**
  1. **`SandboxSpec` & `SandboxRunner` Trait (`policy.rs`):**
     - `SandboxSpec`: `cwd: PathBuf`, `readable_paths: Vec<PathBuf>`, `writable_paths: Vec<PathBuf>` (assigned Project `local_dir` / `worktree` + this Bot's own `memory/`), `denied_paths: Vec<PathBuf>` (`~/.ssh`, `~/.aws`, `~/.gnupg`, `~/.config/gh`, `~/.bot-swarm/packages`, `~/.bot-swarm/vault`, `~/.bot-swarm/state.db`, sibling Bots' workspaces), `allow_network: bool`, `env: HashMap<String, String>`.
     - `SandboxRunner::spawn(&self, spec: SandboxSpec, cmd: &Path, args: &[String], scrubber: Arc<SecretScrubber>) -> Result<SandboxedChild>` (wrapping child `stdout`/`stderr` automatically in `ScrubbingLineReader` from `T2.2`!).
  2. **`NonoSandboxRunner` (`nono_runner.rs`):**
     - Evaluate the `nono` crate (`crates.io/crates/nono`) / `nono` CLI on macOS (Seatbelt) and Linux (`#[cfg(target_os = "linux")]` Landlock):
     - Construct kernel sandbox profile granting read to system binaries (`/usr`, `/bin`, `/opt/homebrew`, toolchain paths), read/write *only* to `spec.writable_paths` + `/tmp/bs-sess-<id>`, and explicitly denying `spec.denied_paths` (including `~/.ssh`, `~/.aws`, `~/.gnupg`, `~/.bot-swarm/packages`, `~/.bot-swarm/vault`, and `.bot-swarm/bots/` config files on macOS Seatbelt).
  3. **`SeparateUserFallbackRunner` (`fallback_user_runner.rs`), removed 2026-12-02 (see the status note above):**
     - Clean fallback implementing `SandboxRunner` via `sudo -n -u <unprivileged_agent_user>` + group ACL staging directory if `nono` is disabled or unsupported on a host, selectable in node config (`sandbox_mode = "nono" | "separate_user"`).
- **Verification:**
  - Automated security test on macOS (`cargo test -p bs-sandbox`):
    1. Spawn `/bin/sh -c "cat $FAKE_HOME/.ssh/id_rsa"` inside `NonoSandboxRunner` -> assert exit code != 0 (`Operation not permitted`).
    2. Spawn `/bin/sh -c "touch $FAKE_BS_HOME/packages/local/pwn"` -> assert exit code != 0 (`Operation not permitted`).
    3. Spawn `/bin/sh -c "echo ok > $ALLOWED_WORKTREE/hello.txt"` -> assert exit code == 0 and file written!
  - Document any Seatbelt toolchain allowances needed for `git` and `claude` in `docs/plan/spikes/res-2-nono-report.md`.

---

## Task `T2.6`: Git Worktree Isolation & Branch Lifecycle Manager (`crates/bs-sandbox`)

- **Depends On:** `T1.2`
- **Files to Create:**
  - `crates/bs-sandbox/src/worktree.rs`
- **Implementation Details (`FR-S13`):**
  - Implement `WorktreeManager` wrapping `git worktree` commands (invoked safely with explicit args, never `sh -c`):
    - `create_task_worktree(repo_root: &Path, worktrees_base_dir: &Path, bot_id: &BotId, session_id: &SessionId, slug: &str) -> Result<TaskWorktree>`:
      - Creates branch `bs/<bot_slug>/<slug>-<short_sess_id>` from current `HEAD` and checks out worktree at `<worktrees_base_dir>/<session_id>`.
    - `inspect_worktree_diff(wt: &TaskWorktree) -> Result<WorktreeSummary>`: returns changed files count, `git status --porcelain`, and unified diff against base commit.
    - `merge_worktree_fast_forward_or_check(repo_root: &Path, wt: &TaskWorktree) -> Result<MergeOutcome>` (`MergedCleanly { commit_sha }` | `ConflictDetected { conflicting_files }`).
    - `cleanup_worktree(repo_root: &Path, wt: &TaskWorktree, delete_branch: bool) -> Result<()>`: runs `git worktree remove --force` and optional `git branch -D`, plus `git worktree prune`.
- **Verification:**
  - Integration test creating a temporary Git repo with an initial commit -> spinning up 2 parallel `TaskWorktree`s modifying different files simultaneously -> committing in both without index lock contention -> inspecting diffs -> merging both cleanly back to `main` -> pruning worktrees and verifying clean disk state.
  - `cargo test -p bs-sandbox`
