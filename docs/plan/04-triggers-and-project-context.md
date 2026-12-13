# Phase 4: Event Trigger Bus & Composable Multi-Source Project Context Connectors

> **Pre-Read Required:** [`00-workspace-and-conventions.md`](./00-workspace-and-conventions.md)
> **Milestone:** `v1.0-mac` (Proactive Automation & Context Layer)
> **Satisfies:** `FR-U4`, `FR-U5`, `FR-U6`, `FR-U14` (sleep/wake), `FR-S4`, `FR-S5`, `SEC-U4`, `SEC-S1`, `SEC-S2`.

---

## Task `T4.1`: Persistent Cron / Interval Scheduler & Sleep/Wake Catch-Up (`crates/bs-core`)

> **Status (2026-12-02).** Wired in both apps by `TriggerHost` (`crates/bs-runtime/src/trigger_host.rs`). It loads the triggers of every trusted, unpaused Bot at start and loads a Bot again when its state or pause flag changes in the World Graph, so a Bot that goes to `PendingConfigTrust` loses its triggers at once. The three engines share the tray's pause flag. The desktop runs the timer loop; the headless daemon ticks the timers in its own loop.

- **Depends On:** `T1.3`, `T1.5`, `T3.2`
- **Files to Create:**
  - `crates/bs-core/src/triggers/scheduler.rs`
  - `crates/bs-core/src/triggers/mod.rs`
- **Implementation Details (`FR-U4`, `FR-U14`, `FR-S4`):**
  - Dependencies: `cron` (or `tokio-cron-scheduler` / `croner`) + `chrono`.
  - **Only load `[[triggers]]` from `BotManifest`s whose `ConfigTrustVerifier` status (`T1.5`) is `Trusted`!** Untrusted `bot.toml` files never register background triggers (`SEC-S2`).
  - Persist `(trigger_key, last_fired_ms, next_fire_ms)` in `timer_cursors` (`bs-storage`). A due slot is claimed (compare-and-set to a 2-minute lease), dispatched, then advanced, so a failed or interrupted dispatch fires again after the lease (review-3 R14).
  - Cron runs in the trigger's optional IANA `tz` (for example `tz = "Europe/Berlin"`), or in the node's local time zone when `tz` is omitted. Evaluation follows DST: a time skipped by spring-forward fires at the first valid time after the gap, and a time repeated by fall-back fires once (review-3 R15).
  - **OS Sleep/Wake Detection & Catch-Up:**
    - Detect wall-clock jumps (`actual_elapsed_ms - monotonic_tick_ms > 30_000`) or explicit OS wake signals (`T4.2`).
    - Apply `CatchUpPolicy`: `RunOnceOnWake` (default—even if 12 hourly ticks were missed overnight while laptop lid was closed, fire **at most 1** catch-up `automation` session, never 12 back-to-back!) or `SkipMissed` (advance `next_fire_ms` to next future slot).
  - Global *Pause All Bots & Triggers* atomic flag (`Arc<AtomicBool>`) wired for the Native Tray safe-mode toggle (`FR-U14`).
- **Verification:**
  - Unit test with controllable `Clock` trait: simulate a 6-hour laptop sleep across an every-15m cron trigger -> assert `RunOnceOnWake` spawns **exactly 1** `SessionKind::Automation` session and advances `next_fire_ms` to the future, and assert `UntrustedModified` `bot.toml` triggers are ignored.
  - `cargo test -p bs-core`

---

## Task `T4.2`: Native OS Environment Hooks & Cooldown Coalescer (`crates/bs-core`)

> **Status (2026-12-02).** `macos_events.rs` listens to `com.apple.screenIsLocked` / `com.apple.screenIsUnlocked` (CoreFoundation distributed notifications) and to IOKit power-source changes, on its own run-loop thread. macOS delivers distributed notifications only through the main thread's run loop, so screen events arrive in the desktop app but not in the headless daemon on macOS; power events arrive in both. System wake is found from a wall-clock jump and sent as `NodeOnline` (the Linux monitor sends the same on wake); there is no IOKit sleep registration, because a missed acknowledgement would delay the Mac's sleep. `fs.changed`: while some trusted Bot has such a trigger, the trigger host watches the root folder of every trusted Project (FSEvents/inotify through `notify`); changes under `.git`, `target`, `node_modules` and `.bot-swarm` are ignored, and the engine batches a burst over its 1 s quiet window. A Bot that edits the Project it watches should set `cooldown_sec`, or its own edits fire it again. The desktop sends `bs://power-throttle` to the skin on start and on each power change (occlusion and idle are not measured yet).

- **Depends On:** `T4.1`
- **Files to Create:**
  - `crates/bs-core/src/triggers/env_hooks.rs`
  - `crates/bs-core/src/triggers/macos_events.rs` (`#[cfg(target_os = "macos")]`)
- **Implementation Details (`FR-U4`, `FR-S4`):**
  - Define normalized `EnvEvent`: `AppStarted`, `ScreenUnlocked`, `ScreenLocked`, `SystemWoke`, `PowerAcConnected`, `PowerOnBattery`, `FsChanged { project_id, paths }`.
  - **macOS Implementation (`macos_events.rs` via `objc2` / `objc2-app-kit` or CoreFoundation `CFNotificationCenterGetDistributedCenter`):**
    - Subscribe to `com.apple.screenIsUnlocked`, `com.apple.screenIsLocked`, `NSWorkspaceDidWakeNotification`, and `IOPSCopyPowerSourcesInfo` changes (emitting battery state both to `TriggerBus` and to Desktop Skin FPS throttler `NFR-S3`).
  - **Cooldown & Debounce Coalescer:**
    - Track `last_triggered_ms` per `(bot_id, trigger_id)` (persisted in `trigger_cooldowns`); suppress duplicate triggers within `cooldown_sec` (e.g., `1800s` on `screen.unlocked`), and debounce `fs.changed` bursts over a `1000ms` quiet window before firing a single `automation` session with batched changed paths.
- **Verification:**
  - Unit tests injecting synthetic `ScreenUnlocked` events 5 times within 10 seconds (`cooldown_sec = 60`) -> assert exactly 1 `automation` session fires; test `FsChanged` burst of 25 files -> assert 1 coalesced `automation` session containing all 25 paths.
  - `cargo test -p bs-core`

---

## Task `T4.3`: Zero-Hub Integration Trigger Bus (HMAC Webhooks, Socket Streams, & Polling) (`crates/bs-core`)

> **Status (2026-12-02).** Wired in both apps by `IntegrationService` (`crates/bs-runtime/src/integrations.rs`). Settings are in `state.db` (key `integrations`); signing secrets and the Slack app-level token are in the secret store under `integration.*`, which Bot secrets cannot name. The webhook listener is off by default and binds `127.0.0.1:8787`; it serves only registered hooks and stops with graceful shutdown (kept-alive connections close too). Slack Socket Mode leases the token for `slack.com` only, sends it through `VaultHttpClient`, and reconnects with backoff (5 s to 5 min). Managed in the Access & Security window and with `bot-swarm-daemon integration`. Not done: Slack replies from a Bot back into Slack. Linear polling is postponed (decided 2026-12-02); Linear webhooks work.

> Dedupe and cooldowns (review-3 R16): each trigger records the event's delivery id (`X-GitHub-Delivery`, `Linear-Delivery`, Slack `event_id`) in `trigger_deliveries` for 72 h, so a provider retry does not start a second automation; a failed dispatch gives the id back. `cooldown_sec` of integration and environment triggers is kept in `trigger_cooldowns`, so it holds across restarts (an `app.started` trigger with a cooldown does not fire on every boot of a crash loop). A trigger that fails does not stop the other triggers that match the same event.

- **Depends On:** `T1.6`, `T2.3`, `T4.1`
- **Files to Create:**
  - `crates/bs-core/src/triggers/integrations.rs`
  - `crates/bs-core/src/triggers/webhooks.rs`
  - `crates/bs-core/src/triggers/slack_socket.rs`
- **Implementation Details (`FR-U4`, `FR-S4`, `SEC-U4`, `SEC-S2`):**
  1. **Verified Inbound Webhook Endpoint (`webhooks.rs` via `axum`):**
     - Bound to `127.0.0.1:<webhook_port>` by default (safe to expose selectively via `tailscale funnel` or LAN config).
     - Route `POST /webhooks/:connector/:hook_id`: verifies cryptographic HMAC signatures **in constant time** (`hmac` + `sha2` + `subtle::ConstantTimeEq`) using secret retrieved directly from `SecretStore` (`X-Hub-Signature-256` for GitHub, `X-Slack-Signature` + replay timestamp window <= 300s for Slack, `Linear-Signature` for Linear). Rejects unsigned/invalid payloads with `401 Unauthorized` before touching any Bot!
  2. **Outbound Socket Mode Adapter (`slack_socket.rs` via `tokio-tungstenite`):**
     - Connects outbound using Vault-held Slack App-Level Token (`xapp-...` never exposed to agents) to receive `message` / `app_mention` events behind home NAT with zero inbound port forwarding.
  3. **Trigger Dispatch:**
     - Match normalized event (`connector = "github"`, `event = "pull_request.merged"`, optional JSON-path filter) against trusted `BotManifest` triggers -> call `PolicyGate::check(TriggerFire)` with `TriggerProvenance::ExternalIntegration { connector, verified_signature: true }` (`SEC-U4`) -> spawn `SessionKind::Automation` (prompt or `workflow` from Phase 5) passing structured JSON event payload as initial context.
- **Verification:**
  - Integration test: POST signed GitHub `pull_request` (`merged: true`) payload -> `202 Accepted` + spawns `SessionKind::Automation` with `ExternalIntegration` provenance; POST tampered body or stale Slack timestamp -> `401 Unauthorized` + 0 sessions spawned.
  - `cargo test -p bs-core`

---

## Task `T4.4`: `ContextConnector` Trait, `ProjectContextManager`, & `LocalDir` Mounts (`crates/bs-core`)

- **Depends On:** `T1.4`, `T1.5`, `T1.6`, `T3.4`
- **Files to Create:**
  - `crates/bs-core/src/context/mod.rs`
  - `crates/bs-core/src/context/local_dir.rs`
- **Implementation Details (`FR-U5`, `FR-U6`, `FR-S5`):**
  - Define async `ContextConnector` trait:
    - `mount_id(&self) -> &str`, `kind(&self) -> &str`
    - `describe_for_preamble(&self) -> ContextMountSummary`
    - `list_items(&self, subpath: Option<&str>) -> Result<Vec<ContextItemMeta>>`
    - `search(&self, query: &str, limit: usize) -> Result<Vec<ContextSearchHit>>`
    - `read_item(&self, item_uri: &str) -> Result<ContextItemContent>`
    - `write_note(&self, rel_path: &str, markdown: &str) -> Result<String>` *(optional; supported on writable mounts and Project `.bot-swarm/context/`)*
    - `sync_cache_mirror(&self, cache_dir: &Path) -> Result<SyncStats>`
  - Wire `ProjectContextManager` into `bs-mcp` (`context.list_mounts`, `context.search`, `context.read`, `context.write_project_note` from `T3.4`), enforcing `PolicyGate::check(ContextAccess { ... })` and checking `ConfigTrustVerifier` (`T1.5`) on `project.toml` before activating mounts.
  - Implement `LocalDirConnector` enforcing canonical-path prefix containment (`fs::canonicalize` must stay inside mount root—preventing `../../` traversal) and writing shared project state notes into `<project_anchor>/context/*.md` (`FR-U5`).
- **Verification:**
  - Unit tests verifying `LocalDirConnector` list/search/read/write_note and asserting symlink or `../` escape outside the mount directory returns `ContextError::PathTraversalDenied`.
  - `cargo test -p bs-core`

> **Status (2026-12-02).** Wired into both apps by `crates/bs-runtime/src/project_context.rs`. One `ProjectContextManager` serves all Projects. A Project's `[[context]]` mounts are registered on first use, only when the Project is trusted and its `project.toml` on disk matches the pinned hash. Every call checks this again; a changed file removes the mounts. The four `context.*` MCP tools use the caller's own Project only, call `PolicyGate::check(ContextAccess)` through the manager, and scrub results and errors. Mount IDs: `project_context` (the notes folder `<anchor>/context/`), then `local_dir`, `ssh_dir`, `google_drive`, `linear` (`<kind>_2` for a second mount of a kind). A relative `local_dir` path starts at the folder that holds `.bot-swarm/`. *(2026-12-13)* The mounts stay in the protected `project.toml`; the Project's name, icon and Bots moved to the unprotected `project.settings.toml`, so a Bot cannot add a mount by editing a file. Mounts are read-only through the tools; `context.write_project_note` (with `append`) writes only to `project_context`. A search over all mounts lists failing mounts in `errors` and keeps the other hits. The headless `ContextSearchReq` goes through the same code and returns hit URIs (it used to match file names under the anchor). The desktop app has no separate context search; its agents use the same MCP tools. A `local_dir` mount is refused when it is inside a core deny entry, inside a user deny entry (unless inside the Project's own folder), or contains any denied path. Not done: `plugin` mounts (listed as a notice), `sync_all_caches` scheduling, and context mounts in the system preamble.

---

## Task `T4.5`: Vault-Backed `SshDir` Remote Context Connector (`crates/bs-core`)

- **Depends On:** `T2.1`, `T2.2`, `T4.4`
- **Files to Create:**
  - `crates/bs-core/src/context/ssh_dir.rs`
- **Implementation Details (`FR-U6`, `FR-S5`, `SEC-S1`):**
  - Dependencies: `russh` + `russh-sftp` + `russh-keys`.
  - Resolve SSH private key (or SSH agent socket) strictly inside Rust from `SecretStore` using the `credential` reference in `ContextMountSpec::SshDir`—**never** writing the private key to `/tmp` or exposing it to CLI sessions.
  - Verify remote host key against `~/.ssh/known_hosts` (or pinned `host_key_sha256` in `project.toml`; never `accept_all` silently!).
  - Implement `list_items` (SFTP `read_dir`), `read_item` (SFTP file read capped at `2 MB`), `write_note` (scoped inside configured remote `path`, preventing `..` escapes), and `search` (remote `rg`/`grep` over SSH exec channel confined to `path`, scrubbed through `SecretScrubber`).
- **Verification:**
  - Spin up an in-process `russh::server::Server` test fixture in `cargo test` with an ephemeral Ed25519 host + client key stored in `InMemorySecretStore` -> verify `list_items`, `read_item`, `search`, path-containment enforcement, and host-key mismatch rejection.
  - `cargo test -p bs-core`

> **Status (2026-12-02).** In use through the runtime. `credential` names a Bot secret (`{{BS_SECRET:<name>}}` or `<name>`, with "use as SSH key" allowed; the value is the private key) or a Bot Swarm-owned key (`ssh-key`, `ssh-key:bot`, `ssh-key:project`, `ssh-key:global`). For each call Core checks the policy (`SecretLeaseRequest`, sink `ssh`), loads the key into a private `ssh-agent` (`SshAgentBroker`, key passed on standard input), and runs `/usr/bin/ssh` / `sftp` with `-F none`, `IdentityAgent=<that agent>` and no default key files, so the user's own keys and `ssh_config` are not used. The agent stops when the call ends. Host keys are checked against `<user home>/.ssh/known_hosts` (`StrictHostKeyChecking=yes`). Still the `OpenSshCliTransport`, not `russh`: the pinned `host_key_sha256` is not enforced by the CLI transport (only the mock checks it), and there is no `host_key_sha256` field in `ContextMountSpec::SshDir` yet.

---

## Task `T4.6`: Vault-Backed `GoogleDrive` & `Linear` Context Connectors + Cache Mirror (`crates/bs-core`)

- **Depends On:** `T2.3`, `T4.4`
- **Files to Create:**
  - `crates/bs-core/src/context/google_drive.rs`
  - `crates/bs-core/src/context/linear.rs`
- **Implementation Details (`FR-U6`, `FR-S5`):**
  - Both connectors perform all HTTPS requests through `VaultHttpClient` (`T2.3`) using `{{BS_SECRET:...}}` leases restricted to `["www.googleapis.com"]` and `["api.linear.app"]` respectively.
  1. **`GoogleDriveConnector` (`google_drive.rs`):**
     - Lists files inside configured `folder_id` (`files.list` with `'folder_id' in parents and trashed = false`).
     - Reads Google Docs via `files.export` (`mimeType=text/markdown` or `text/plain`) and plain text/markdown files via `alt=media`.
     - When `cache_mirror = true`, incrementally syncs changed docs (by `modifiedTime`) into `<project_anchor>/context-cache/gdrive/<sanitized_name>.md` so local CLI tools (`claude` grep) can search mirrored docs offline/instantly.
  2. **`LinearConnector` (`linear.rs`):**
     - GraphQL client querying team/project issues, descriptions, states, and comments (`issues(filter: ...)`), supporting `search`, `read_item` (`linear://issue/ACME-123` rendered as structured markdown), and `sync_cache_mirror` (`context-cache/linear/ACME-123.md`), plus cursor delta polling feeding `TriggerBus` (`linear.issue_updated` in `T4.3`).
- **Verification:**
  - Integration tests using `wiremock` (or local `axum` mock servers) mocking Google Drive REST v3 and Linear GraphQL endpoints -> verify search, markdown export, incremental `context-cache/` mirroring, and zero raw OAuth/API token leakage in returned `ContextItemContent`.
  - `cargo test -p bs-core`

> **Status (2026-12-02).** In use through the runtime. `credential` names a Bot secret whose allowed hosts must include `www.googleapis.com` or `api.linear.app`. For each call Core checks the policy (`SecretLeaseRequest`, sink `https`), mints a lease for that one host bound to a one-call session, sends the requests through `VaultHttpClient`, and revokes the lease afterwards. A secret that needs per-use approval is refused. The secret's value is also added to the connector's scrubber, so an API answer that repeats it is redacted. Tests: `crates/bs-runtime/tests/project_context.rs` (mock Drive, Linear and SSH transports through the MCP backend). Not done: OAuth refresh for Google tokens, scheduled cache mirroring, and the Linear poller feeding `TriggerBus`.
